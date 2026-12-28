//! The host is the only machine running gameplay. The guest loads the same save and moves its
//! existing drawings through the normal Place, PlayingRows, selection and camera systems.
use std::collections::HashMap;

use bevy::prelude::*;
use paragon_coop::{Prop, Snapshot, Unit};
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
    poses: HashMap<u32, Pose>,
    props: HashMap<u32, u32>,
}

struct Pose {
    host: u32,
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

fn move_to(w: &mut Rules, id: u32, u: &Unit, alpha: f32) {
    let Some(place) = w.place(id) else { return };
    let from = place.position.glam();
    let to = Vec3::from_array(u.position);
    let delta = (u.facing - place.facing() + 180.0).rem_euclid(360.0) - 180.0;
    let d2 = from.distance_squared(to);
    if d2 == 0.0 && delta.abs() < 0.001 {
        return;
    }
    // Smooth only normal traversal. Snap teleports, first observations and the final millimetre.
    let snap = alpha >= 1.0 || d2 > 9.0;
    let position = if snap || d2 <= 0.000001 {
        to
    } else {
        from.lerp(to, alpha)
    };
    let facing = if snap || delta.abs() < 0.1 {
        u.facing
    } else {
        place.facing() + delta * alpha
    };
    if let Some(place) = w.place_mut(id) {
        place.position = position.core();
        place.set_facing(facing);
    }
}

fn update_unit(w: &mut Rules, id: u32, u: &Unit, target: Option<u32>, alpha: f32) {
    move_to(w, id, u, alpha);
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

fn animate(game: &mut paragon_core::game::Game<'_>, id: u32, u: &Unit, old: Option<&Pose>) -> Pose {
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

/// Called on the guest before InputDispatchSet. Returns the LOCAL actor ID for native controls.
pub(crate) fn apply(world: &mut World, snapshot: &Snapshot) -> Result<Option<u32>, &'static str> {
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
    let alpha = if snapshot.paused {
        1.0
    } else {
        world
            .get_resource::<Time<Real>>()
            .map_or(1.0, |t| 1.0 - (-28.0 * t.delta_secs()).exp())
    };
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
            update_unit(game.world, id, u, target, if old.is_none() { 1.0 } else { alpha });
            poses.insert(id, animate(game, id, u, old));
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
        move_to(&mut w, ally, &u, 0.5);
        let p = w.place(ally).unwrap();
        assert_eq!(p.position, Position::new(1.0, 0.0, 0.0));
        assert!((p.facing().abs() - 180.0).abs() < 0.01);
        u.position = [25.0, 0.0, 0.0];
        move_to(&mut w, ally, &u, 0.05);
        assert_eq!(w.place(ally).unwrap().position, Position::new(25.0, 0.0, 0.0));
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
