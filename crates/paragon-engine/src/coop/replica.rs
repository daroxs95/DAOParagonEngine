//! The host is the only machine running gameplay. The guest loads the same save and moves its
//! existing drawings through the normal Place, PlayingRows, selection and camera systems.
use std::{collections::HashMap, sync::Arc};

use bevy::prelude::*;
use paragon_coop::{Input, Prop, Snapshot, Unit};
use paragon_core::{
    animation::{body_trees, play::Played, playing::PlayingRows},
    game::{
        combat::{
            HEALTH, MANA_STAMINA,
            combat_data::{CombatState, DrawnHand},
        },
        party::selection,
    },
    world::{
        World as Rules,
        properties::PropertyValue,
        state::object::{Object, ObjectType},
    },
};

use crate::{
    camera::CameraTarget,
    creature::clipset::ClipSet,
    movement::ground::Ground,
    scripting::{objects::drawing_in, rules},
    vector::{ToCore, ToGlam},
    world::{level::hero::Walker, rooms::RoomVisibility},
};

fn area_name(area: &Object) -> &str {
    if area.tag.is_empty() { &area.resref } else { &area.tag }
}

fn in_area(w: &Rules, o: &Object, area: u32) -> bool {
    o.kind == ObjectType::Creature
        && w.activity(o.id).is_some_and(|a| a.is_active() && !a.destroy_pending)
        && w.place(o.id).is_some_and(|p| p.area == area)
        && w.creature(o.id).is_some()
}

fn party(w: &Rules, id: u32) -> bool {
    id == w.hero() || w.party_state().membership.active().contains(&id)
}

fn clip(world: &World, id: u32, mut row: i32, moving: bool) -> (i32, f32) {
    let Some(drawing) = drawing_in(world, id) else {
        return (row, 1.0);
    };
    // Row zero represents a movement blend tree. Send its walk/run cycle so the guest can
    // animate the native body without following a second path or consuming root motion.
    let node = if moving
        && row == 0
        && let Some(walker) = world.get::<Walker>(drawing)
    {
        if walker.running && walker.run.is_some() {
            row = 70;
            walker.run
        } else {
            row = 56;
            walker.walk
        }
    } else {
        world.get::<ClipSet>(drawing).and_then(ClipSet::main)
    };
    let speed = node
        .and_then(|n| world.get::<AnimationPlayer>(drawing)?.animation(n))
        .map_or(1.0, |a| a.speed());
    (row, speed)
}

fn capture_unit(w: &Rules, o: &Object) -> Option<Unit> {
    let id = o.id;
    let place = w.place(id)?;
    let combat = &w.creature(id)?.combat;
    let rows = w.playing_rows(id);
    let moving = w.moving(id);
    let (action, speed) = clip(w.ecs(), id, rows.map_or(0, PlayingRows::current).max(0), moving);
    let unit = Unit {
        id,
        tag: o.tag.clone(),
        template: o.resref.clone(),
        hero: id == w.hero(),
        party: party(w, id),
        position: place.position.glam().to_array(),
        facing: place.facing(),
        hp: w.property(id, HEALTH, PropertyValue::Current),
        stamina: w.property(id, MANA_STAMINA, PropertyValue::Current),
        dead: w.creature_dead(id),
        target: combat.attack_target(),
        fighting: combat.state().is_in_combat(),
        armed: [combat.main_hand_drawn(), combat.off_hand_drawn()],
        moving,
        action,
        plays: rows.map_or(0, PlayingRows::plays),
        speed,
    };
    unit.valid().then_some(unit)
}

/// Keep every party member first, then the creatures closest to player two. In particular a
/// crowded level must not force the guest's own actor out of the packet.
pub(crate) fn capture(world: &World, actor: Option<u32>, paused: bool) -> Option<Snapshot> {
    if super::party::loading(world) {
        return None;
    }
    let w = rules::rules(world);
    let area = selection::get_controlled_creature_area(w)?;
    let focus = actor
        .and_then(|id| w.place(id))
        .or_else(|| w.place(selection::controlled(w.party_state())))?;
    let mut objects: Vec<_> = w
        .objects()
        .filter(|o| in_area(w, o, area))
        .filter_map(|o| {
            let distance = w.place(o.id)?.position.glam().distance_squared(focus.position.glam());
            Some((!party(w, o.id), distance, o))
        })
        .collect();
    objects.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then(a.2.id.cmp(&b.2.id))
    });
    let units: Vec<_> = objects
        .into_iter()
        .filter_map(|(_, _, o)| capture_unit(w, o))
        .take(Snapshot::MAX_UNITS)
        .collect();
    let actor = actor.filter(|&id| units.iter().any(|u| u.id == id && u.party && !u.dead));
    // The local asset index supplies the actual objects. Only live state and
    // identity are sent for the nearby doors and other usable scenery.
    let mut scene: Vec<_> = w
        .objects()
        .filter(|o| o.kind == ObjectType::Placeable)
        .filter_map(|o| {
            let p = w.place(o.id)?;
            if p.area != area || !w.activity(o.id).is_some_and(|a| a.is_active() && !a.destroy_pending) {
                return None;
            }
            let door = w.area_rooms(area).is_some_and(|rooms| rooms.is_door(o.id));
            let prop = Prop {
                id: o.id,
                tag: o.tag.clone(),
                template: o.resref.clone(),
                position: p.position.to_array(),
                door,
                state: w.placeable(o.id)?.state(),
            };
            prop.valid().then(|| (p.position.distance(focus.position), prop))
        })
        .collect();
    scene.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
    let mut snapshot = Snapshot {
        area,
        area_tag: area_name(w.get(area)?).to_owned(),
        actor,
        paused: paused || actor.is_none(),
        world_ms: w.world_ms(),
        units,
        props: scene.into_iter().take(Snapshot::MAX_PROPS).map(|p| p.1).collect(),
        message: String::new(),
        ..Default::default()
    };
    if let Some(id) = actor {
        if let Some(abilities) = w.abilities(id) {
            snapshot.cooldowns = abilities
                .cooldowns()
                .entries()
                .iter()
                .filter(|e| Snapshot::valid_cooldown(e.ability(), e.tag(), e.left(), e.duration()))
                .take(Snapshot::MAX_COOLDOWNS)
                .map(|e| (e.ability(), e.tag().to_owned(), e.left(), e.duration()))
                .collect();
        }
        for &mode in &w.creature(id)?.modal {
            if (1..=paragon_coop::MAX_TALENT_ID).contains(&mode) && !snapshot.modes.contains(&mode) {
                snapshot.modes.push(mode);
                if snapshot.modes.len() == Snapshot::MAX_MODES {
                    break;
                }
            }
        }
    }
    Some(snapshot)
}

#[derive(Resource, Default)]
struct Replica {
    generation: u32,
    frame: Option<Arc<Snapshot>>,
    actor: Option<u32>,
    start: Start,
    poses: HashMap<u32, Pose>,
    props: HashMap<u32, u32>,
}

struct Pose {
    host: u32,
    motion: Motion,
    drawing: Option<Entity>,
    row: i32,
    plays: u32,
    combat_trees: bool,
    armed: [bool; 2],
    speed: f32,
}

/// Never guess that the two loads assigned identical object IDs. An unresolved
/// click stays unresolved, especially for direct attacks and friendly spells.
pub(super) fn host_id(world: &World, local: u32) -> Option<u32> {
    let replica = world.get_resource::<Replica>()?;
    if generation(world) != replica.generation {
        return None;
    }
    replica
        .poses
        .get(&local)
        .map(|p| p.host)
        .or_else(|| replica.props.get(&local).copied())
}

/// The guest doesn't advance combat time. Feed its existing quickbar the host's
/// timers and sustained modes, without running a spell or ticking its scripts.
fn show_abilities(w: &mut Rules, actor: u32, state: &Snapshot) {
    if let Some(abilities) = w.abilities_mut(actor) {
        let timers = abilities.cooldowns_mut();
        let finished: Vec<_> = timers
            .entries()
            .iter()
            .filter(|e| {
                e.left() > 0.
                    && !state
                        .cooldowns
                        .iter()
                        .any(|(id, tag, ..)| *id == e.ability() && tag.eq_ignore_ascii_case(e.tag()))
            })
            .map(|e| (e.ability(), e.tag().to_owned()))
            .collect();
        for (id, tag) in finished {
            timers.set_exact(id, &tag, 0., 0.);
        }
        for (id, tag, left, duration) in &state.cooldowns {
            timers.set_exact(*id, tag, *left, *duration);
        }
    }
    if let Some(creature) = w.creature_mut(actor)
        && creature.modal != state.modes
    {
        // The quickbar reads the instance's GUI status separately from the
        // active modes. Reflect transitions here without running any scripts.
        let previous = std::mem::replace(&mut creature.modal, state.modes.clone());
        for id in previous {
            if !state.modes.contains(&id) {
                creature.set_ability_gui_attribute(true, true, id, 0);
            }
        }
        for &id in &state.modes {
            creature.set_ability_gui_attribute(true, true, id, 1);
        }
    }
}

fn generation(world: &World) -> u32 {
    world.get_resource::<rules::RulesReplaced>().map_or(0, |r| r.0)
}

fn ensure_replica(world: &mut World) {
    let generation = generation(world);
    if world
        .get_resource::<Replica>()
        .is_none_or(|r| r.generation != generation)
    {
        world.insert_resource(Replica {
            generation,
            ..Default::default()
        });
    }
}

/// Disconnects and bad frames cannot let the guest's own AI take over.
pub(crate) fn suspend(world: &mut World) {
    if super::in_play(world) {
        ensure_replica(world);
        world.resource_mut::<Replica>().frame = None;
        world.resource_mut::<Replica>().start = Start::Held;
        rules::rules_mut(world).set_paused(true, false);
    }
}

/// Let the normal loading mode run until a new local area is ready.
pub(crate) fn reset(world: &mut World) {
    if let Some(old) = world.remove_resource::<Replica>()
        && old.generation == generation(world)
        && rules::has_rules(world)
    {
        rules::rules_mut(world).set_paused(false, false);
    }
}

/// Called in lieu of the world's gameplay pass only. Native drawing, animation, the HUD and the
/// local camera continue in the ordinary Bevy frame. Leave loading switches to the normal path.
pub(crate) fn present(world: &mut World) -> bool {
    let Some(replica) = world.get_resource::<Replica>() else {
        return false;
    };
    if replica.generation != generation(world) || !super::in_play(world) {
        return false;
    }
    // The guest skips ClientPass, including its clip cleanup. Bevy holds the final
    // sample of a finished upper-body clip until this visual-only system releases it.
    // Do not run clip event dispatch, which would also apply hits and equip events.
    let _ = world.run_system_cached(crate::scripting::performer::combat_moves::finish_overlays);
    let frame = world.get_resource::<Time<crate::frame::Frame>>();
    let (total, dt) = frame.map_or((0.0, 0.0), |t| (t.elapsed_secs_f64(), t.delta_secs()));
    let elapsed = world.get_resource::<Time>().map_or(0.0, Time::elapsed_secs_f64);
    let real = world.get_resource::<Time<Real>>().map_or(0.0, Time::delta_secs);
    let w = rules::rules_mut(world);
    w.set_frame_clock(total);
    w.advance_clock(elapsed);
    w.frame_effects_mut().explore_colour_fade(dt);
    paragon_core::world::objects::scene::tick_scene(w, real);
    true
}

fn matches_local(w: &Rules, area: u32, o: &Object, u: &Unit) -> bool {
    in_area(w, o, area)
        && (o.id == w.hero()) == u.hero
        && party(w, o.id) == u.party
        && o.tag == u.tag
        && o.resref == u.template
}

/// IDs usually agree for two loads of a single save. Where they differ, only a unique tag and
/// template with the same party role can substitute. A packet never creates or recruits an actor.
fn map_units(w: &Rules, area: u32, units: &[Unit]) -> HashMap<u32, u32> {
    let mut result = HashMap::with_capacity(units.len());
    let mut unresolved = HashMap::new();
    for u in units {
        if w.get(u.id).is_some_and(|o| matches_local(w, area, o, u)) {
            result.insert(u.id, u.id);
        } else if !u.tag.is_empty() || !u.template.is_empty() {
            unresolved
                .entry((u.hero, u.party, u.tag.as_str(), u.template.as_str()))
                .and_modify(|candidate| *candidate = None)
                .or_insert(Some((u.id, None)));
        }
    }
    if unresolved.is_empty() {
        return result;
    }
    // At most one walk of the guest's object list, even if a checkpoint has changed every ID.
    // A duplicated name on either side cannot resolve a missing or reassigned ID.
    for o in w.objects().filter(|o| in_area(w, o, area)) {
        let key = (o.id == w.hero(), party(w, o.id), o.tag.as_str(), o.resref.as_str());
        if let Some(candidate) = unresolved.get_mut(&key) {
            *candidate = match *candidate {
                Some((host, None)) if !result.contains_key(&o.id) => Some((host, Some(o.id))),
                _ => None,
            };
        }
    }
    for (host, local) in unresolved.into_values().flatten() {
        if let Some(local) = local {
            result.insert(host, local);
        }
    }
    result
}

// Keep the camera and feet advancing between packets. Chasing a stationary network
// position with a fresh easing curve every render frame produces a repeated lurch.
// Only authoritative positions contribute to velocity, even during a local key press.
#[derive(Clone, Copy)]
struct Motion {
    position: Vec3,
    facing: f32,
    velocity: Vec3,
    ahead: f32,
}

impl Motion {
    // Bridge a missed 30 Hz update without letting a stalled connection carry an actor away.
    const MAX_AHEAD: f32 = 0.080;

    fn sample(u: &Unit, last: Option<&Pose>, interval_ms: Option<i64>) -> Self {
        let position = Vec3::from_array(u.position);
        let mut velocity = Vec3::ZERO;
        if u.moving
            && !u.dead
            && let Some(previous) = last.map(|p| p.motion)
            && let Some(interval_ms) = interval_ms
        {
            if interval_ms == 0 && position == previous.position {
                return Self {
                    facing: u.facing,
                    ..previous
                };
            }
            if (5..=200).contains(&interval_ms) {
                let v = (position - previous.position) * (1000.0 / interval_ms as f32);
                // Abrupt placements, warps and very short samples cannot predict a stride.
                if v.length_squared() <= 100.0 {
                    velocity = v;
                }
            }
        }
        Self {
            position,
            facing: u.facing,
            velocity,
            ahead: 0.0,
        }
    }

    fn advance(&mut self, w: &mut Rules, id: u32, frame: Option<f32>, fresh: bool) {
        let dt = frame.unwrap_or_default();
        let travel = if fresh {
            dt.min(Self::MAX_AHEAD)
        } else {
            let previous = self.ahead;
            self.ahead = (previous + dt).min(Self::MAX_AHEAD);
            self.ahead - previous
        };
        let Some(place) = w.place(id) else { return };
        let from = place.position.glam();
        let to = self.position + self.velocity * self.ahead;
        let delta = (self.facing - place.facing() + 180.0).rem_euclid(360.0) - 180.0;
        if from == to && delta.abs() < 0.001 {
            return;
        }
        // Carry constant-speed motion straight through, easing only the correction.
        // On first observation, pause, teleport or a long stall show the host's exact pose.
        let snap = frame.is_none() || from.distance_squared(self.position) > 9.0;
        let alpha = 1.0 - (-24.0 * dt).exp();
        let predicted = from + self.velocity * travel;
        let position = if snap {
            self.position
        } else if predicted.distance_squared(to) <= 0.000001 {
            to
        } else {
            predicted.lerp(to, alpha)
        };
        let facing = if snap || delta.abs() < 0.1 {
            self.facing
        } else {
            place.facing() + delta * alpha
        };
        if let Some(place) = w.place_mut(id) {
            place.position = position.core();
            place.set_facing(facing);
        }
    }
}

/// Give the lead companion one short, collision-checked step while waiting for
/// the first host movement sample. A held key cannot extend or renew the step.
#[derive(Default)]
enum Start {
    #[default]
    Ready,
    Held,
    Preview {
        actor: u32,
        host: u32,
        from: Vec3,
        to: Vec3,
        direction: Vec2,
        elapsed: f32,
    },
}

impl Start {
    const DISTANCE: f32 = 0.20;
    const DURATION: f32 = 0.085;

    fn sample(
        &mut self,
        actor: u32,
        unit: &Unit,
        direction: Vec2,
        dt: f32,
        check: impl FnOnce(Vec3, Vec2) -> Option<Vec3>,
    ) -> Option<(Vec3, f32)> {
        let origin = Vec3::from_array(unit.position);
        if unit.moving || unit.dead || !matches!(unit.action, 0 | 1) || dt > 0.1 {
            *self = Self::Held;
            return None;
        }
        if matches!(self, Self::Ready) {
            *self = Self::Held;
            let to = check(origin, origin.truncate() + direction * Self::DISTANCE)?;
            *self = Self::Preview {
                actor,
                host: unit.id,
                from: origin,
                to,
                direction,
                elapsed: 0.0,
            };
        }
        let Self::Preview {
            actor: local,
            host,
            from,
            to,
            direction: initial,
            elapsed,
        } = self
        else {
            return None;
        };
        *elapsed += dt;
        if *local != actor || *host != unit.id || *from != origin || initial.dot(direction) < 0.98 || *elapsed > 0.16 {
            *self = Self::Held;
            return None;
        }
        let progress = (*elapsed / Self::DURATION).min(1.0);
        let heading = (-initial.x).atan2(initial.y).to_degrees();
        let turn = (heading - unit.facing + 180.0).rem_euclid(360.0) - 180.0;
        Some((from.lerp(*to, progress), unit.facing + turn.clamp(-45., 45.) * progress))
    }
}

fn clear_step(world: &mut World, actor: u32, from: Vec3, goal: Vec2) -> Option<Vec3> {
    use paragon_core::{
        game::effects::{FLAG_DISABLE_INPUT, FLAG_MOVEMENT_DISABLED, queries::effects_flags},
        world::placement::{controller_stands, controller_wanted},
    };
    rules::with_tables(world, |game| {
        let w = &*game.world;
        let ground = w.ecs().get_resource::<Ground>()?;
        let place = w.place(actor)?;
        if w.world_held()
            || w.paused()
            || place.placement.manual
            || place.position.glam().distance_squared(from) > 0.001
            || !controller_stands(w, game.tables, actor)
            || effects_flags(w, game.tables, actor) & (FLAG_DISABLE_INPUT | FLAG_MOVEMENT_DISABLED) != 0
        {
            return None;
        }
        let floor = ground.ground_height(goal.extend(from.z).to_array())?;
        if (floor.point[2] - from.z).abs() > 0.10 {
            return None;
        }
        let replica = w.ecs().resource::<Replica>();
        let nearby: Vec<_> = replica
            .poses
            .iter()
            .filter_map(|(&id, pose)| {
                let pos = pose.motion.position;
                (id != actor && pos.distance_squared(from) < 9.0 && controller_stands(w, game.tables, id))
                    .then(|| (pos.core(), controller_wanted(w, game.tables, id)))
            })
            .collect();
        // Use the ordinary physics sweep, declining slides, falls and steps up.
        let step = ground.controller_step(
            from.to_array(),
            goal.to_array(),
            controller_wanted(w, game.tables, actor),
            &nearby,
            &mut Default::default(),
            Start::DURATION,
        );
        let feet = step.feet.glam();
        (step.grounded
            && !step.flags.sides
            && !step.flags.up
            && feet.truncate().distance_squared(goal) < 0.0001
            && (feet.z - from.z).abs() <= 0.10)
            .then(|| from + (feet - from).clamp_length_max(Start::DISTANCE))
    })
}

/// Runs after sampling guest controls. Only the displayed place changes. As
/// soon as the host moves, or on release or timeout, Motion eases the residual
/// offset away without ever feeding it back into the authoritative samples.
pub(super) fn predict_movement(world: &mut World, actor: Option<u32>, state: &Snapshot, keys: Input) {
    let Some(mut replica) = world.get_resource_mut::<Replica>() else {
        return;
    };
    let Some(direction) = Vec2::from_array(keys.direction()).try_normalize() else {
        replica.start = Start::Ready;
        return;
    };
    if matches!(replica.start, Start::Held) {
        return;
    }
    let mut start = std::mem::replace(&mut replica.start, Start::Held);
    let Some(actor) = actor.filter(|id| Some(*id) == replica.actor) else {
        return;
    };
    let Some(host) = replica.poses.get(&actor).map(|p| p.host) else {
        return;
    };
    if state.paused || state.aim.is_some() || state.actor != Some(host) || keys.caster.is_some() || keys.changes_party()
    {
        return;
    }
    let Some(unit) = state.units.iter().find(|u| u.id == host) else {
        return;
    };
    let Some(dt) = world.get_resource::<Time<Real>>().map(Time::delta_secs) else {
        return;
    };
    if let Some((at, facing)) = start.sample(actor, unit, direction, dt, |from, goal| {
        clear_step(world, actor, from, goal)
    }) && let Some(place) = rules::rules_mut(world).place_mut(actor)
    {
        place.position = at.core();
        place.set_facing(facing);
    }
    world.resource_mut::<Replica>().start = start;
}

fn update_unit(w: &mut Rules, id: u32, u: &Unit, target: Option<u32>) {
    // The local room graph still runs after the world pass. Refresh the visibility bit normally
    // written by the full creature update so a guest can see into newly entered rooms.
    let darkness = w.ecs().get_resource::<RoomVisibility>().map_or(Some(0.0), |rooms| {
        rooms.darkness_of_room(|| w.ecs().get_resource::<Ground>()?.room_of(w, id))
    });
    paragon_core::world::creature::room_visibility::refresh_shown_in_room(w, id, darkness);
    for (property, value) in [(HEALTH, u.hp), (MANA_STAMINA, u.stamina)] {
        if w.property(id, property, PropertyValue::Current) != value {
            w.store_property(id, property, PropertyValue::Current, value);
        }
    }
    if w.moving(id) != u.moving {
        w.set_moving(id, u.moving);
    }
    if w.creature(id).is_some_and(|c| {
        let combat = &c.combat;
        combat.state().is_in_combat() != u.fighting
            || combat.attack_target() != target
            || [combat.main_hand_drawn(), combat.off_hand_drawn()] != u.armed
    }) && let Some(c) = w.creature_mut(id)
    {
        c.combat.set_state(if u.fighting {
            CombatState::InCombat
        } else {
            CombatState::Out
        });
        c.combat.set_attack_target(target);
        c.combat.set_weapons_drawn(u.armed[0], DrawnHand::Main);
        c.combat.set_weapons_drawn(u.armed[1], DrawnHand::Off);
    }
}

/// A saved draw or sheathe can already be in progress when the first snapshot
/// takes over. Its final pose must not override the synchronized hands and idle.
fn release_loaded_stance(world: &mut World, drawing: Entity) {
    let Ok(mut body) = world.get_entity_mut(drawing) else {
        return;
    };
    let Ok((mut set, mut player)) = body.get_components_mut::<(&mut ClipSet, &mut AnimationPlayer)>() else {
        return;
    };
    for i in (0..set.overlays().len()).rev() {
        let (node, row) = set.overlays()[i];
        if row == paragon_core::game::performing::overlay_row(true)
            || row == paragon_core::game::performing::overlay_row(false)
        {
            set.finish_overlay(&mut player, node);
        }
    }
}

/// Walking and running belong to the movement graph. A normal action-row
/// lookup can resolve to the idle replacement or miss the movement-only clip.
/// Drive just the visible cycle, without advancing another movement controller.
fn play_stride(world: &mut World, drawing: Entity, row: i32, combat: bool, speed: f32) -> Option<()> {
    use crate::{creature::clipset::MOVEMENT_ANIMATION, scripting::performer::Performer};
    let mut body = world.get_entity_mut(drawing).ok()?;
    let (performer, mut clips, mut player) = body
        .get_components_mut::<(&Performer, &mut ClipSet, &mut AnimationPlayer)>()
        .ok()?;
    let graph = performer.movement.as_ref()?;
    let combat = combat && graph.combat.is_some();
    let tree = graph.active(combat);
    let node = if row == 70 {
        tree.run.or(tree.walk_forward)
    } else {
        tree.walk_forward.or(tree.run)
    }?;
    let previous = clips.main().filter(|&n| {
        graph.exploring.contains_motion_leaf(n)
            || graph.combat.as_ref().is_some_and(|tree| tree.contains_motion_leaf(n))
    });
    let phase = previous.and_then(|n| player.animation(n)).map(|a| a.seek_time());
    if previous != Some(node) {
        clips.stop_movement_leaves(&mut player, &[]);
    }
    let blend = if phase.is_some() {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_millis(125)
    };
    clips.activate_motion(combat, blend);
    clips
        .show(&mut player, MOVEMENT_ANIMATION, node, blend, false)
        .repeat()
        .set_speed(speed)
        .set_seek_time(phase.unwrap_or_default());
    let groups = if Some(node) == tree.run {
        (0., 1., 0., 0.)
    } else {
        (1., 0., 1., 0.)
    };
    clips.set_movement_group_state(groups, &[(node, 1.)]);
    clips.set_movement_leaves(&[node]);
    Some(())
}

fn animate(game: &mut paragon_core::game::Game<'_>, id: u32, u: &Unit, old: Option<&Pose>, motion: Motion) -> Pose {
    let w = &mut *game.world;
    let row = match u.action {
        0 | 1 if u.dead => 3,
        0 if u.moving => 70,
        0 => 1,
        row => row,
    };
    let drawing = drawing_in(w.ecs(), id);
    let drawn = w.creature(id).is_some_and(|c| c.combat.weapons_drawn());
    let combat_trees = paragon_core::game::performing::combat_trees_asked_by(row).unwrap_or(u.fighting || drawn);
    // A stopped movement tree can still report its final cycle's zero speed.
    // EnterIdle plays the pause at normal speed, independent of locomotion.
    let speed = if u.action == 0 && row == 1 { 1.0 } else { u.speed };
    let body = w.playing_rows(id);
    let pose = Pose {
        host: u.id,
        motion,
        drawing,
        // A drawing can precede its body on load. Do not cache an unplayed row.
        row: if body.is_some() { row } else { 0 },
        plays: u.plays,
        combat_trees,
        armed: u.armed,
        speed,
    };
    let Some(body) = body else { return pose };
    let new_body = old.is_none_or(|p| p.drawing != drawing || p.row == 0);
    let stance_changed = new_body
        || body.combat_trees() != combat_trees
        || old.is_some_and(|p| p.armed != u.armed || p.combat_trees != combat_trees);
    // A repeat of the same network frame must never restart an attack. A new play of the same
    // one-shot must restart it, while walking and idle loops can continue uninterrupted.
    let looping = matches!(row, 1 | 56 | 70);
    let same_play = body.current() == row && old.is_some_and(|p| p.row == row && (p.plays == u.plays || looping));
    if new_body && let Some(entity) = drawing {
        release_loaded_stance(w.ecs_mut(), entity);
    }
    if stance_changed {
        // hang_weapons moves the prop by its hand flags. Matching the same native
        // tree order also selects the corresponding armed or relaxed body clip.
        body_trees::set_combat_trees(w, game.tables, id, combat_trees);
        body_trees::update_weapon_trees_on_body(w, game.tables, id, drawn);
    }
    if same_play && !new_body && !(stance_changed && looping) {
        if old.is_some_and(|p| p.speed != speed)
            && let Some(drawing) = drawing
            && let Some(node) = w.ecs().get::<ClipSet>(drawing).and_then(ClipSet::main)
            && let Some(mut player) = w.ecs_mut().get_mut::<AnimationPlayer>(drawing)
            && let Some(animation) = player.animation_mut(node)
        {
            animation.set_speed(speed);
        }
        return pose;
    }
    let Some(entity) = w.entity_of(id) else { return pose };
    if u.party && std::env::var("PARAGON_COOP_TEST_INPUT").as_deref() == Ok("1") {
        eprintln!(
            "NATIVE guest pose actor={id} row={row} speed={speed} hands={:?} combat_trees={combat_trees}",
            u.armed
        );
    }
    if let Some(mut rows) = w.ecs_mut().get_mut::<PlayingRows>(entity) {
        rows.play(row, Some(game.tables));
        if u.moving
            && matches!(row, 56 | 70)
            && let Some(drawing) = drawing
            && play_stride(w.ecs_mut(), drawing, row, combat_trees, speed).is_some()
        {
            return pose;
        }
        // show_played resolves this row from the local model. Never enqueue a gameplay action,
        // activate an ability, process a hit or integrate root motion in response to a packet.
        if w.ecs().contains_resource::<Messages<Played>>() {
            w.ecs_mut().write_message(Played {
                object: id,
                row,
                speed,
                blend: 8.0,
                restart: true,
            });
        }
    }
    pose
}

/// The party bar and selection rings read the full list. Only a new lead should
/// move the camera or reset the character currently shown by the GUI.
fn show_selection(w: &mut Rules, lead: u32, group: &[u32]) {
    if w.party_state().selection.ids() == group {
        return;
    }
    if selection::controlled(w.party_state()) == lead {
        // The native list setter also sends a focus reset when only the other
        // members change. Keep any earlier notifications, e.g. from a load.
        type FocusChanges = Messages<selection::SelectionChanged>;
        let pending = std::mem::take(&mut *w.ecs_mut().resource_mut::<FocusChanges>());
        selection::set_selection_list(w, group, true);
        *w.ecs_mut().resource_mut::<FocusChanges>() = pending;
        return;
    }
    selection::set_selection_list(w, group, true);
    if w.ecs().contains_resource::<Messages<CameraTarget>>() {
        w.ecs_mut().write_message(CameraTarget::Snap);
    }
}

/// Only motion changes between packets. Leave the host's abilities, animation
/// events, props and ID mapping alone on the intervening render frames.
pub(super) fn apply_frame(world: &mut World, snapshot: &Arc<Snapshot>) -> Result<Option<u32>, &'static str> {
    if !super::in_play(world) {
        return Ok(None);
    }
    if let Some(replica) = world.get_resource::<Replica>()
        && replica.generation == generation(world)
        && replica.frame.as_ref().is_some_and(|last| Arc::ptr_eq(last, snapshot))
    {
        let actor = replica.actor;
        if !snapshot.paused
            && let Some(time) = world.get_resource::<Time<Real>>()
        {
            let dt = time.delta_secs();
            world.resource_scope(|world, mut replica: Mut<Replica>| {
                let w = rules::rules_mut(world);
                for (&id, pose) in &mut replica.poses {
                    pose.motion.advance(w, id, Some(dt), false);
                }
            });
        }
        return Ok(actor);
    }
    let actor = apply(world, snapshot)?;
    if snapshot.units.is_empty() {
        return Ok(actor);
    }
    let mut replica = world.resource_mut::<Replica>();
    replica.frame = Some(snapshot.clone());
    replica.actor = actor;
    Ok(actor)
}

/// Called on the guest before InputDispatchSet. Returns the LOCAL actor ID for native controls.
fn apply(world: &mut World, snapshot: &Snapshot) -> Result<Option<u32>, &'static str> {
    if !super::in_play(world) {
        return Ok(None);
    }
    if !snapshot.valid() {
        suspend(world);
        return Err("Invalid co-op frame");
    }
    if snapshot.units.is_empty() {
        suspend(world);
        return Ok(None);
    }
    let w = rules::rules(world);
    let area = selection::get_controlled_creature_area(w);
    let Some(area) = area.filter(|&a| {
        w.get(a)
            .is_some_and(|o| area_name(o) == snapshot.area_tag && (!snapshot.area_tag.is_empty() || snapshot.area == a))
    }) else {
        suspend(world);
        return Err("Different area. Load the same save as the host");
    };
    let ids = map_units(w, area, &snapshot.units);
    // Resolve the whole group before moving or highlighting any member.
    let Some(group) = snapshot
        .selected()
        .iter()
        .map(|host| {
            ids.get(host)
                .copied()
                .filter(|&id| party(w, id) && w.creature(id).is_some_and(|c| c.control.controllable))
        })
        .collect::<Option<Vec<_>>>()
    else {
        suspend(world);
        return Err("Companion missing. Load the same save as the host");
    };
    let actor = group.first().copied();
    ensure_replica(world);
    let interval_ms = world
        .resource::<Replica>()
        .frame
        .as_ref()
        .filter(|old| !old.paused && !snapshot.paused)
        .map(|old| snapshot.world_ms.saturating_sub(old.world_ms))
        .filter(|ms| (0..=200).contains(ms));
    let dt = world
        .get_resource::<Time<Real>>()
        .map(Time::delta_secs)
        .filter(|dt| *dt <= 0.2);
    let last = std::mem::take(&mut world.resource_mut::<Replica>().poses);
    let mut poses = HashMap::with_capacity(ids.len());
    let mut props = HashMap::with_capacity(snapshot.props.len());
    rules::with_tables(world, |game| {
        for prop in &snapshot.props {
            let id = prop.id;
            if game
                .world
                .get(id)
                .is_some_and(|o| o.kind == ObjectType::Placeable && o.tag == prop.tag && o.resref == prop.template)
                && game.world.place(id).is_some_and(|p| {
                    p.area == area && p.position.glam().distance_squared(Vec3::from_array(prop.position)) < 0.01
                })
                && game.world.placeable(id).is_some()
            {
                props.insert(id, prop.id);
                paragon_core::world::objects::placeable::mirror_state(game, id, prop.state);
            }
        }
        for u in &snapshot.units {
            let Some(&id) = ids.get(&u.id) else { continue };
            let old = last.get(&id).filter(|p| p.host == u.id);
            let target = u.target.and_then(|t| ids.get(&t).copied());
            let mut motion = Motion::sample(u, old, interval_ms);
            let step = dt.filter(|_| old.is_some() && interval_ms.is_some());
            motion.advance(game.world, id, step, interval_ms != Some(0));
            update_unit(game.world, id, u, target);
            poses.insert(id, animate(game, id, u, old, motion));
        }
    });
    world.resource_mut::<Replica>().poses = poses;
    world.resource_mut::<Replica>().props = props;
    let w = rules::rules_mut(world);
    w.set_paused(snapshot.paused || actor.is_none(), false);
    if let Some(id) = actor {
        show_abilities(w, id, snapshot);
        show_selection(w, id, &group);
    }
    Ok(actor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scripting::{objects::spawn_drawing, performer::places::draw_places};
    use paragon_core::{game::party::membership, math::Vec3 as Position};

    fn game(offset: bool) -> (Rules, u32, u32) {
        let mut w = Rules::default();
        let hero = w.hero();
        let area = w.add(ObjectType::Area, "field", "field", w.module(), Position::ZERO);
        w.put_in_area(hero, area);
        w.store_property(hero, HEALTH, PropertyValue::Current, 20.0);
        if offset {
            w.add(ObjectType::Creature, "extra", "", area, Position::ZERO);
        }
        let ally = w.add(ObjectType::Creature, "ally", "ally.utc", area, Position::ZERO);
        let enemy = w.add(ObjectType::Creature, "enemy", "enemy.utc", area, Position::ZERO);
        membership::set_follower_state(&mut w, ally, membership::ACTIVE);
        for id in [ally, enemy] {
            w.store_property(id, HEALTH, PropertyValue::Current, 15.0);
        }
        (w, ally, enemy)
    }

    #[test]
    fn sustained_icons_follow_host_mode_changes_without_casting() {
        let (host, ally, _) = game(false);
        let (mut guest, local, _) = game(true);
        let mut frame = capture(host.ecs(), Some(ally), false).unwrap();
        frame.modes = vec![7];
        show_abilities(&mut guest, local, &frame);
        assert_eq!(guest.creature(local).unwrap().ability_status(7), 1);
        frame.modes.clear();
        show_abilities(&mut guest, local, &frame);
        assert_eq!(guest.creature(local).unwrap().ability_status(7), 0);
    }

    #[test]
    fn guest_selection_tracks_local_members_without_refocusing_or_cancelling_aim() {
        use selection::SelectionChanged;
        let (mut host, a, b) = game(false);
        let (mut guest, local_a, local_b) = game(true);
        membership::set_follower_state(&mut host, b, membership::ACTIVE);
        membership::set_follower_state(&mut guest, local_b, membership::ACTIVE);
        guest.ecs_mut().init_resource::<Messages<CameraTarget>>();
        guest.forget_told::<SelectionChanged>();
        let mut frame = capture(host.ecs(), Some(a), false).unwrap();
        assert_eq!(apply(guest.ecs_mut(), &frame), Ok(Some(local_a)));
        assert_eq!(guest.party_state().selection.ids(), &[local_a]);
        guest.input_mut().aim.begin_targeting(
            &mut paragon_core::gui::Interface::default(),
            &|_, _, _| None,
            5,
            local_a,
            paragon_core::scripting::value::OBJECT_INVALID,
            paragon_core::game::combat::ability::TARGET_GROUND,
        );
        let generation = guest.input().aim.aim().unwrap().generation;
        frame.aim = Some((1, 5));
        frame.selection = vec![a, b];
        for _ in 0..2 {
            assert_eq!(apply(guest.ecs_mut(), &frame), Ok(Some(local_a)));
            assert_eq!(guest.party_state().selection.ids(), &[local_a, local_b]);
            assert_eq!(selection::controlled(guest.party_state()), local_a);
            assert_eq!(host_id(guest.ecs(), local_b), Some(b));
        }
        frame.selection.clear();
        assert_eq!(apply(guest.ecs_mut(), &frame), Ok(Some(local_a)));
        assert_eq!(guest.party_state().selection.ids(), &[local_a]);
        assert_eq!(guest.input().aim.aim().unwrap().generation, generation);
        assert_eq!(
            guest.take_told::<SelectionChanged>(),
            [SelectionChanged { controlled: local_a }]
        );
        assert_eq!(guest.ecs().resource::<Messages<CameraTarget>>().len(), 1);

        guest.input_mut().aim.end();
        frame.aim = None;
        frame.actor = Some(b);
        frame.selection = vec![b, a];
        assert_eq!(apply(guest.ecs_mut(), &frame), Ok(Some(local_b)));
        assert_eq!(guest.party_state().selection.ids(), &[local_b, local_a]);
        assert_eq!(
            guest.take_told::<SelectionChanged>(),
            [SelectionChanged { controlled: local_b }]
        );
        assert_eq!(guest.ecs().resource::<Messages<CameraTarget>>().len(), 2);
    }

    #[test]
    fn unresolved_group_member_cannot_partially_replace_the_selection() {
        let (mut host, a, b) = game(false);
        let (mut guest, _, _) = game(true);
        membership::set_follower_state(&mut host, b, membership::ACTIVE);
        let mut frame = capture(host.ecs(), Some(a), false).unwrap();
        frame.selection = vec![a, b];
        assert!(frame.valid());
        assert!(apply(guest.ecs_mut(), &frame).is_err());
        assert_eq!(guest.party_state().selection.ids(), &[guest.hero()]);
    }

    #[test]
    fn native_drawing_selection_vitals_and_target_follow_the_host_even_when_ids_differ() {
        let (mut host, ally, enemy) = game(false);
        let (mut guest, local_ally, local_enemy) = game(true);
        assert_ne!(ally, local_ally);
        let drawing = spawn_drawing(guest.ecs_mut(), local_ally, Transform::default());
        guest.ecs_mut().init_resource::<Messages<CameraTarget>>();
        let at = Position::new(1.0, 2.0, 3.0);
        host.place_mut(ally).unwrap().position = at;
        host.place_mut(ally).unwrap().set_facing(90.0);
        host.set_moving(ally, true);
        host.store_property(ally, MANA_STAMINA, PropertyValue::Current, 9.0);
        host.store_property(enemy, HEALTH, PropertyValue::Current, 5.0);
        let combat = &mut host.creature_mut(ally).unwrap().combat;
        combat.set_state(CombatState::InCombat);
        combat.set_attack_target(Some(enemy));
        combat.set_weapons_drawn(true, DrawnHand::Main);
        let frame = capture(host.ecs(), Some(ally), false).unwrap();
        assert!(frame.valid());
        assert_eq!(apply(guest.ecs_mut(), &frame), Ok(Some(local_ally)));
        assert_eq!(host_id(guest.ecs(), local_ally), Some(ally));
        assert_eq!(host_id(guest.ecs(), local_enemy), Some(enemy));
        assert_eq!(host_id(guest.ecs(), u32::MAX), None);
        assert_eq!(selection::controlled(host.party_state()), host.hero());
        assert_eq!(selection::controlled(guest.party_state()), local_ally);
        assert_eq!(guest.ecs().resource::<Messages<CameraTarget>>().len(), 1);
        assert_eq!(guest.place(local_ally).unwrap().position, at);
        assert!(guest.moving(local_ally));
        assert_eq!(guest.property(local_ally, MANA_STAMINA, PropertyValue::Current), 9.0);
        assert_eq!(guest.property(local_enemy, HEALTH, PropertyValue::Current), 5.0);
        let combat = &guest.creature(local_ally).unwrap().combat;
        assert_eq!(combat.attack_target(), Some(local_enemy));
        assert!(combat.state().is_in_combat() && combat.main_hand_drawn());
        assert!(present(guest.ecs_mut()));
        let mut schedule = Schedule::default();
        schedule.add_systems(draw_places);
        schedule.run(guest.ecs_mut());
        let transform = guest.ecs().get::<Transform>(drawing).unwrap();
        assert_eq!(transform.translation, at.glam());
        assert!((transform.rotation * Vec3::Y).distance(-Vec3::X) < 0.001);
        host.store_property(enemy, HEALTH, PropertyValue::Current, 0.0);
        let frame = capture(host.ecs(), Some(ally), false).unwrap();
        assert_eq!(apply(guest.ecs_mut(), &frame), Ok(Some(local_ally)));
        assert!(guest.creature_dead(local_enemy));
    }

    #[test]
    fn native_stride_continues_across_packets_and_a_walk_to_run_change() {
        use crate::creature::anim::{MovementGraph, MovementTreeGroups, MovementTreeNodes};
        use crate::scripting::performer::Performer;
        use bevy::animation::RepeatAnimation;
        let (host, ally, _) = game(false);
        let (mut guest, local, _) = game(true);
        let mut graph = AnimationGraph::new();
        let base = graph.root;
        let groups = MovementTreeGroups::new(&mut graph, base);
        let mut tree = MovementTreeNodes::new(groups);
        let walk = graph.add_clip(Handle::default(), 1., groups.walk_forward);
        let run = graph.add_clip(Handle::default(), 1., groups.run);
        tree.walk_forward = Some(walk);
        tree.run = Some(run);
        let mut performer = Performer::new(base, Default::default());
        performer.movement = Some(MovementGraph {
            exploring: tree,
            combat: None,
            strafe_speed: None,
            strafe_clip_speed: 0.,
        });
        let drawing = spawn_drawing(
            guest.ecs_mut(),
            local,
            (performer, AnimationPlayer::default(), ClipSet::default()),
        );
        guest.insert_part(local, PlayingRows::default());
        let mut frame = capture(host.ecs(), Some(ally), false).unwrap();
        for (index, row) in [56, 56, 70].into_iter().enumerate() {
            let unit = frame.units.iter_mut().find(|u| u.id == ally).unwrap();
            unit.action = row;
            unit.plays += 1;
            unit.moving = true;
            unit.speed = 1.25;
            apply(guest.ecs_mut(), &frame).unwrap();
            let mut player = guest.ecs_mut().get_mut::<AnimationPlayer>(drawing).unwrap();
            let node = if row == 56 { walk } else { run };
            let cycle = player.animation_mut(node).unwrap();
            assert_eq!(cycle.repeat_mode(), RepeatAnimation::Forever);
            assert_eq!(cycle.speed(), 1.25);
            if index > 0 {
                assert_eq!(cycle.seek_time(), 0.3);
            }
            cycle.set_seek_time(0.3);
        }
        assert!(
            guest
                .ecs()
                .get::<AnimationPlayer>(drawing)
                .unwrap()
                .animation(walk)
                .is_none()
        );
    }

    #[test]
    fn first_frame_clears_a_saved_weapon_draw_and_releases_finished_overlays() {
        use crate::scripting::performer::Performer;
        use bevy::animation::RepeatAnimation;
        use paragon_core::game::performing::{WEAPON_BLEND, overlay_row};

        let (host, ally, _) = game(false);
        let (mut guest, local, _) = game(false);
        let draw = AnimationNodeIndex::new(1);
        let hit = AnimationNodeIndex::new(2);
        let mut player = AnimationPlayer::default();
        let mut set = ClipSet::default();
        set.play_overlay(&mut player, draw, overlay_row(true), WEAPON_BLEND);
        set.play_overlay(&mut player, hit, 103, WEAPON_BLEND);
        let performer = Performer::new(AnimationNodeIndex::new(0), Default::default());
        let drawing = spawn_drawing(guest.ecs_mut(), local, (performer, player, set));
        guest.insert_part(local, PlayingRows::default());
        let mut frame = capture(host.ecs(), Some(ally), false).unwrap();
        frame.units.iter_mut().find(|u| u.id == ally).unwrap().speed = 0.0;
        apply(guest.ecs_mut(), &frame).unwrap();
        assert_eq!(guest.playing(local), Some(1));
        assert_eq!(guest.ecs().resource::<Replica>().poses[&local].speed, 1.0);
        {
            let mut player = guest.ecs_mut().get_mut::<AnimationPlayer>(drawing).unwrap();
            assert!(player.animation(draw).is_none());
            player.animation_mut(hit).unwrap().set_repeat(RepeatAnimation::Count(0));
        }
        assert!(present(guest.ecs_mut()));
        assert!(
            guest
                .ecs()
                .get::<AnimationPlayer>(drawing)
                .unwrap()
                .animation(hit)
                .is_none()
        );
    }

    #[test]
    fn late_body_and_sheathing_restore_the_idle_even_if_the_snapshot_row_is_unchanged() {
        let (host, ally, _) = game(false);
        let (mut guest, local, _) = game(false);
        let mut frame = capture(host.ecs(), Some(ally), false).unwrap();
        guest.ecs_mut().init_resource::<Messages<Played>>();
        apply(guest.ecs_mut(), &frame).unwrap();
        guest.insert_part(local, PlayingRows::default());
        apply(guest.ecs_mut(), &frame).unwrap();
        assert_eq!(guest.playing(local), Some(1));
        for drawn in [true, false] {
            frame.units.iter_mut().find(|u| u.id == ally).unwrap().armed = [drawn, false];
            apply(guest.ecs_mut(), &frame).unwrap();
            assert_eq!(guest.playing_rows(local).unwrap().combat_trees(), drawn);
            apply(guest.ecs_mut(), &frame).unwrap();
        }
        assert_eq!(guest.ecs().resource::<Messages<Played>>().len(), 3);
        // A restored save can start a different local clip after the first packet.
        let entity = guest.entity_of(local).unwrap();
        guest.ecs_mut().get_mut::<PlayingRows>(entity).unwrap().play(100, None);
        apply(guest.ecs_mut(), &frame).unwrap();
        assert_eq!(guest.playing(local), Some(1));
        assert_eq!(guest.ecs().resource::<Messages<Played>>().len(), 4);
    }

    #[test]
    fn attacks_animate_once_per_play_without_guest_combat_orders() {
        let (mut host, ally, _) = game(false);
        let (mut guest, local, _) = game(false);
        host.insert_part(ally, PlayingRows::default()).unwrap().play(120, None);
        guest.insert_part(local, PlayingRows::default());
        guest.ecs_mut().init_resource::<Messages<Played>>();
        let mut frame = capture(host.ecs(), Some(ally), false).unwrap();
        for _ in 0..3 {
            assert_eq!(apply(guest.ecs_mut(), &frame), Ok(Some(local)));
        }
        assert_eq!(guest.playing(local), Some(120));
        assert_eq!(guest.ecs().resource::<Messages<Played>>().len(), 1);
        frame.units.iter_mut().find(|u| u.id == ally).unwrap().plays += 1;
        apply(guest.ecs_mut(), &frame).unwrap();
        assert_eq!(guest.ecs().resource::<Messages<Played>>().len(), 2);
    }

    #[test]
    fn mismatches_cannot_create_units_or_assign_nonparty_actors() {
        let (host, ally, _) = game(false);
        let (mut guest, _, _) = game(false);
        let before = guest.objects().count();
        let mut frame = capture(host.ecs(), Some(ally), false).unwrap();
        frame.area_tag = "elsewhere".into();
        assert!(apply(guest.ecs_mut(), &frame).is_err());
        assert!(guest.paused() && present(guest.ecs_mut()));
        frame.area_tag = "field".into();
        frame.actor = frame.units.iter().find(|u| !u.party).map(|u| u.id);
        assert!(apply(guest.ecs_mut(), &frame).is_err());
        frame.actor = Some(ally);
        frame.units.iter_mut().find(|u| u.id == ally).unwrap().template = "other.utc".into();
        assert!(apply(guest.ecs_mut(), &frame).is_err());
        assert_eq!(guest.objects().count(), before);
        assert_eq!(selection::controlled(guest.party_state()), guest.hero());
        assert_eq!(guest.property(guest.hero(), HEALTH, PropertyValue::Current), 20.0);
    }

    #[test]
    fn missing_ids_do_not_bind_to_ambiguous_names_or_share_a_local_unit() {
        let (host, ally, enemy) = game(false);
        let (mut guest, _, local_enemy) = game(true);
        let area = guest.place(local_enemy).unwrap().area;
        let frame = capture(host.ecs(), Some(ally), false).unwrap();
        let mut unit = frame.units.into_iter().find(|u| u.id == enemy).unwrap();
        let other = Unit {
            id: 987,
            ..unit.clone()
        };
        assert!(map_units(&guest, area, &[unit.clone(), other.clone()]).is_empty());
        unit.id = local_enemy;
        let ids = map_units(&guest, area, &[unit, other.clone()]);
        assert_eq!(ids.len(), 1);
        assert_eq!(ids.get(&local_enemy), Some(&local_enemy));
        guest.add(ObjectType::Creature, "enemy", "enemy.utc", area, Position::ZERO);
        assert!(map_units(&guest, area, &[other]).is_empty());
    }

    #[test]
    fn interpolate_nearby_motion_across_the_angle_wrap_but_snap_teleports() {
        let (mut w, ally, _) = game(false);
        let mut u = capture_unit(&w, w.get(ally).unwrap()).unwrap();
        w.place_mut(ally).unwrap().set_facing(179.0);
        u.position = [2.0, 0.0, 0.0];
        u.facing = -179.0;
        Motion::sample(&u, None, None).advance(&mut w, ally, Some(2.0_f32.ln() / 24.0), true);
        let p = w.place(ally).unwrap();
        assert!(p.position.distance(Position::new(1.0, 0.0, 0.0)) < 0.0001);
        assert!((p.facing().abs() - 180.0).abs() < 0.01);
        u.position = [25.0, 0.0, 0.0];
        Motion::sample(&u, None, None).advance(&mut w, ally, Some(0.005), true);
        assert_eq!(w.place(ally).unwrap().position, Position::new(25.0, 0.0, 0.0));
    }

    #[test]
    fn speculative_step_stops_on_acknowledgement_and_never_renews_on_a_held_key() {
        let (w, id, _) = game(false);
        let mut unit = capture_unit(&w, w.get(id).unwrap()).unwrap();
        let flat = |from: Vec3, goal: Vec2| Some(goal.extend(from.z));
        let mut start = Start::Ready;
        let first = start.sample(id, &unit, Vec2::X, 0.016, flat).unwrap().0;
        assert!(first.x > 0.0 && first.x < Start::DISTANCE);
        unit.position[0] = 0.01;
        assert!(start.sample(id, &unit, Vec2::X, 0.016, flat).is_none());
        assert!(start.sample(id, &unit, Vec2::X, 0.016, flat).is_none());
        let mut start = Start::Ready;
        assert!(start.sample(id, &unit, Vec2::X, 0.016, |_, _| None).is_none());
        assert!(start.sample(id, &unit, Vec2::X, 0.016, flat).is_none());
        let mut start = Start::Ready;
        assert!(start.sample(id, &unit, Vec2::X, 0.016, flat).is_some());
        unit.moving = true;
        assert!(start.sample(id, &unit, Vec2::X, 0.016, flat).is_none());
    }

    #[test]
    fn unconfirmed_step_reconciles_to_stationary_host_and_cannot_move_a_paused_guest() {
        let (mut host, ally, enemy) = game(false);
        for id in [host.hero(), enemy] {
            host.place_mut(id).unwrap().position.x = 5.;
        }
        let (mut guest, local, _) = game(true);
        let mut clock = Time::<Real>::default();
        clock.advance_by(std::time::Duration::from_millis(10));
        guest.ecs_mut().insert_resource(clock);
        let mut frame = Arc::new(capture(host.ecs(), Some(ally), false).unwrap());
        let keys = Input {
            y: 1.0,
            ..Default::default()
        };
        apply_frame(guest.ecs_mut(), &frame).unwrap();
        // A missing collision scene cannot authorize even the short visual step.
        predict_movement(guest.ecs_mut(), Some(local), &frame, keys);
        assert_eq!(guest.place(local).unwrap().position, Position::ZERO);
        predict_movement(guest.ecs_mut(), Some(local), &frame, Input::default());
        guest.ecs_mut().insert_resource(Ground::test_slope(45_f32.to_radians()));
        predict_movement(guest.ecs_mut(), Some(local), &frame, keys);
        assert_eq!(guest.place(local).unwrap().position, Position::ZERO);
        predict_movement(guest.ecs_mut(), Some(local), &frame, Input::default());
        guest.ecs_mut().insert_resource(Ground::test_slope(0.));
        for i in 0..80 {
            apply_frame(guest.ecs_mut(), &frame).unwrap();
            predict_movement(guest.ecs_mut(), Some(local), &frame, keys);
            let x = guest.place(local).unwrap().position.x;
            assert!((0.0..=Start::DISTANCE + 0.0001).contains(&x));
            if i == 10 {
                assert!((x - Start::DISTANCE).abs() < 0.01);
            }
        }
        assert_eq!(guest.place(local).unwrap().position, Position::ZERO);
        assert!(!guest.moving(local));
        predict_movement(guest.ecs_mut(), Some(local), &frame, Input::default());
        Arc::make_mut(&mut frame).paused = true;
        apply_frame(guest.ecs_mut(), &frame).unwrap();
        predict_movement(guest.ecs_mut(), Some(local), &frame, keys);
        assert_eq!(guest.place(local).unwrap().position, Position::ZERO);
    }

    #[test]
    fn guest_keeps_a_steady_stride_at_render_rate_between_host_packets() {
        let (host, ally, _) = game(false);
        let (mut guest, local, _) = game(true);
        let mut clock = Time::<Real>::default();
        clock.advance_by(std::time::Duration::from_millis(10));
        guest.ecs_mut().insert_resource(clock);
        let mut frame = Arc::new(capture(host.ecs(), Some(ally), false).unwrap());
        let mut last = 0.0;
        // A 100 Hz guest following a 25 Hz host at 4 m/s. Introduce a short gap
        // and a repeated packet, both of which used to stall the camera.
        for tick in 0..=60 {
            if tick % 4 == 0 && tick != 44 {
                let state = Arc::make_mut(&mut frame);
                state.world_ms = tick * 10;
                let unit = state.units.iter_mut().find(|u| u.id == ally).unwrap();
                unit.position[0] = tick as f32 * 0.04;
                unit.moving = true;
            } else if tick == 45 {
                frame = Arc::new((*frame).clone());
            }
            assert_eq!(apply_frame(guest.ecs_mut(), &frame), Ok(Some(local)));
            let x = guest.place(local).unwrap().position.x;
            if tick > 30 {
                assert!(
                    ((x - last) - 0.04).abs() < 0.007,
                    "uneven stride at {tick}: {last} -> {x}"
                );
            }
            last = x;
        }
        // No more packets: prediction is limited even with the movement bit still set.
        for _ in 0..100 {
            apply_frame(guest.ecs_mut(), &frame).unwrap();
        }
        let held = guest.place(local).unwrap().position.x;
        assert!(held > 2.4 && held <= 2.4 + Motion::MAX_AHEAD * 4.0 + 0.001);

        let state = Arc::make_mut(&mut frame);
        state.paused = true;
        state.world_ms += 20;
        for _ in 0..5 {
            apply_frame(guest.ecs_mut(), &frame).unwrap();
            assert!((guest.place(local).unwrap().position.x - 2.4).abs() < 0.001);
        }
    }

    #[test]
    fn disconnect_holds_guest_until_resumed_and_allows_native_reloads() {
        let (mut guest, ally, _) = game(false);
        let frame = capture(guest.ecs(), Some(ally), false).unwrap();
        assert!(!present(guest.ecs_mut()));
        assert_eq!(apply(guest.ecs_mut(), &Snapshot::default()), Ok(None));
        assert!(guest.paused() && present(guest.ecs_mut()));
        assert_eq!(apply(guest.ecs_mut(), &frame), Ok(Some(ally)));
        assert!(!guest.paused());
        suspend(guest.ecs_mut());
        assert!(guest.paused() && present(guest.ecs_mut()));
        reset(guest.ecs_mut());
        assert!(!guest.paused() && !present(guest.ecs_mut()));
        suspend(guest.ecs_mut());
        guest.ask_new_game();
        assert!(!present(guest.ecs_mut()));
        assert_eq!(apply(guest.ecs_mut(), &frame), Ok(None));
    }

    #[test]
    fn crowded_area_keeps_party_and_nearest_npc() {
        let (mut host, ally, enemy) = game(false);
        let area = host.place(ally).unwrap().area;
        let hero = host.hero();
        host.place_mut(hero).unwrap().position = Position::new(1000.0, 0.0, 0.0);
        for x in 1..=Snapshot::MAX_UNITS {
            host.add(
                ObjectType::Creature,
                "crowd",
                "",
                area,
                Position::new(x as f32, 0.0, 0.0),
            );
        }
        let frame = capture(host.ecs(), Some(ally), false).unwrap();
        assert!(frame.valid());
        assert_eq!(frame.units.len(), Snapshot::MAX_UNITS);
        for id in [hero, ally, enemy] {
            assert!(frame.units.iter().any(|u| u.id == id));
        }
    }
}
