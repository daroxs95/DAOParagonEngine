//! One guest drives an existing companion through the game's own player orders. The game,
//! including pathfinding, perception, script events and ability costs, stays on the host.

use bevy::prelude::*;
use paragon_core::{
    ai::in_way::FLAG_FOLLOW,
    game::{
        Game,
        abilities::{gate, held::AbilityType},
        combat::{self, HEALTH, ability},
        commands::{CommandData, Location, MOVE_TO_LOCATION},
        effects::{FLAG_DISABLE_COMBAT, FLAG_DISABLE_INPUT, FLAG_MOVEMENT_DISABLED, queries::effects_flags},
        party::{GuestControlled, follow, membership, selection},
    },
    gui::{GameMode, explore_actions, quickbar},
    scripting::value::OBJECT_INVALID,
    tables::abi_base,
    world::{World as Rules, game::Data, properties::PropertyValue},
};

use crate::{
    conversation::{
        cutscene::Cutscenes,
        dialogue::{open_conversation::Dialogue, talks::Talks},
    },
    coords::to_bevy,
    save::savegame::loading::LoadTracker,
    scripting::rules,
    ui::loadscreen::LoadScreen,
    vector::{ToCore, ToGlam},
    world::transition::ActiveLoad,
};

#[derive(Clone, Copy, Default)]
pub(super) struct GuestInput {
    /// Host-only memory of the companion before a refresh. Never read from the wire.
    pub preferred: Option<u32>,
    /// Camera-relative keys already rotated into game XY. Never a position supplied by a peer.
    pub direction: Vec2,
    pub cycle: bool,
    pub companion: Option<u8>,
    pub cycle_enemy: bool,
    pub attack: bool,
    pub ability: bool,
    pub slot: Option<u8>,
    pub talent: Option<i32>,
}

#[derive(Clone, Default)]
pub(super) struct GuestView {
    pub actor: Option<u32>,
    /// Feet in Bevy world coordinates.
    pub position: Vec3,
    pub name: String,
    pub target: Option<String>,
    pub hp: f32,
    pub max_hp: f32,
    pub status: &'static str,
    pub paused: bool,
}

const REACH: f32 = 25.0;
const WALK_AHEAD: f32 = 2.5;
const RETARGET_MS: i64 = 120;

#[derive(Clone, Copy)]
struct Walk {
    id: u64,
    goal: paragon_core::math::Vec3,
    direction: Vec2,
    sent_ms: i64,
}

#[derive(Resource)]
struct Seat {
    actor: u32,
    entity: Entity,
    area: u32,
    generation: u32,
    target: Option<u32>,
    walk: Option<Walk>,
    // Holding a direction across an attack must not immediately replace the order with a move.
    wait_for_neutral: bool,
    notice: Option<(&'static str, i64)>,
}

fn available(w: &Rules, id: u32, area: u32) -> bool {
    let party = w.party_state();
    id != w.hero()
        && id != selection::controlled(party)
        && !party.selection.ids().contains(&id)
        && w.activity(id).is_some_and(|a| a.is_active() && !a.destroy_pending)
        && w.creature(id).is_some_and(|c| c.control.controllable)
        && !w.creature_dead(id)
        && w.place(id)
            .is_some_and(|p| p.area == area && p.position.glam().is_finite())
}

/// Keep the simulation and visible models near both players alive. Story scenes retain
/// their own level-of-detail origin. A disconnected guest contributes no extra origin.
pub(crate) fn guest_focus(w: &Rules) -> Option<paragon_core::math::Vec3> {
    let seat = w.ecs().get_resource::<Seat>()?;
    if !w.game_mode_controller().mode().is_explore_or_combat() || !GuestControlled::owns(w, seat.actor) {
        return None;
    }
    Some(w.place(seat.actor)?.position)
}

/// Re-check the active roster every frame. A host selection (including multi-select) wins.
fn choose(w: &Rules, area: u32, previous: Option<u32>, cycle: bool) -> Option<u32> {
    let roster = w.party_state().membership.active();
    let start = previous
        .and_then(|id| roster.iter().position(|&m| m == id))
        .map_or(0, |i| i + usize::from(cycle));
    roster
        .iter()
        .cycle()
        .skip(start)
        .take(roster.len())
        .copied()
        .find(|&id| available(w, id, area))
}

/// Resolve the same party bar as the native portrait strip, then check ownership here.
fn requested_companion(w: &Rules, area: u32, slot: u8) -> Result<u32, &'static str> {
    let bar = paragon_core::game::party::party_bar::party_bar(w);
    let Some(&id) = slot.checked_sub(1).and_then(|i| bar.members.get(usize::from(i))) else {
        return Err("Party slot is empty");
    };
    if id == w.hero() {
        return Err("Player 1 controls the hero");
    }
    let party = w.party_state();
    if id == selection::controlled(party) || party.selection.ids().contains(&id) {
        return Err("Selected by Player 1");
    }
    if !party.membership.active().contains(&id) || !available(w, id, area) {
        return Err("Companion unavailable");
    }
    Ok(id)
}

fn nearest_enemy(w: &Rules, actor: u32) -> Option<u32> {
    cycle_hostile(w, actor, w.creature(actor)?.perception.perceived(), None)
}

fn cycle_hostile(w: &Rules, actor: u32, perceived: impl Iterator<Item = u32>, previous: Option<u32>) -> Option<u32> {
    let origin = w.place(actor)?;
    let candidates = perceived.filter_map(|target| {
        let p = w.place(target)?;
        let distance = p.position.distance(origin.position);
        (target != actor
            && p.area == origin.area
            && distance <= REACH
            && !membership::in_party(w, target)
            && w.activity(target).is_some_and(|a| a.is_active() && !a.destroy_pending)
            && w.creature(target).is_some_and(|c| c.concealment.stealth_mode == 0)
            && !w.creature_dead(target)
            && combat::hostile_to(w, target, actor))
        .then_some((target, distance))
    });
    let order = |a: &(u32, f32), b: &(u32, f32)| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0));
    let Some(previous) = previous else {
        return candidates.min_by(order).map(|(id, _)| id);
    };
    let mut list: Vec<_> = candidates.collect();
    list.sort_unstable_by(order);
    let next = list.iter().position(|&(id, _)| id == previous).map_or(0, |i| i + 1);
    list.get(next).or_else(|| list.first()).map(|&(id, _)| id)
}

fn refresh_target(w: &Rules, actor: u32, previous: Option<u32>, cycle: bool) -> Option<u32> {
    let perception = &w.creature(actor)?.perception;
    if cycle {
        cycle_hostile(w, actor, perception.perceived(), previous)
    } else {
        // Check just the locked enemy between taps. Never retain a lost or hidden target.
        let target = previous.filter(|&id| perception.perceives(id))?;
        cycle_hostile(w, actor, std::iter::once(target), None)
    }
}

struct GuestAbility {
    slot: Option<i32>,
    id: i32,
    mask: i32,
}

/// Resolve the request against the host's learned spells and talents only. A book
/// entry need not be slotted, but cannot select an item, passive or scripted action.
fn learned_ability(
    w: &Rules,
    data: &dyn Data,
    actor: u32,
    id: i32,
    slot: Option<i32>,
) -> Result<GuestAbility, &'static str> {
    if id <= 0 {
        return Err("Ability unavailable");
    }
    let kind = match abi_base::ability_type(data, id) {
        Some(1) => AbilityType::Talent,
        Some(2) => AbilityType::Spell,
        Some(ability::ITEM_TYPE) => return Err("Guest cannot use items"),
        _ => return Err("Unsupported ability"),
    };
    if !w.abilities(actor).is_some_and(|a| a.of_type(kind).contains(&id)) {
        return Err("Ability unavailable");
    }
    if abi_base::process_with_event(data, id) != 0 {
        return Err("Unsupported ability");
    }
    match abi_base::use_type(data, id) {
        Some(1 | 2 | 4) => {}
        Some(3) => return Err("Passive ability"),
        _ => return Err("Unsupported ability"),
    }
    let mask = abi_base::target_type(data, id).unwrap_or_default();
    Ok(GuestAbility { slot, id, mask })
}

/// An explicit slot may be a self spell or a sustained ability. R is always offensive.
/// Only accept a known talent or spell from this companion's current bar on the host.
fn quick_ability(w: &Rules, data: &dyn Data, actor: u32, requested: Option<u8>) -> Result<GuestAbility, &'static str> {
    let bar = w.interface().quickbars.get(&actor).ok_or("No quickbar available")?;
    let read = |slot: i32, item: &quickbar::QuickSlot| {
        if item.is_item() {
            return Err("Guest cannot use items");
        }
        learned_ability(w, data, actor, item.ability, Some(slot))
    };
    if let Some(key) = requested {
        if !(1..=10).contains(&key) {
            return Err("Invalid quickbar slot");
        }
        let slot = i32::from(key) - 1;
        return read(slot, bar.slots.get(&(bar.current, slot)).ok_or("Empty quickbar slot")?);
    }
    bar.slots
        .range((bar.current, 0)..(bar.current, quickbar::QUICKSLOTS))
        .filter_map(|(&(_, slot), item)| read(slot, item).ok())
        .find(|a| a.mask & ability::TARGET_HOSTILE != 0)
        .ok_or("No offensive ability slotted")
}

fn act(
    game: &mut Game<'_>,
    actor: u32,
    locked: Option<u32>,
    skill: bool,
    requested: Option<u8>,
    talent: Option<i32>,
) -> &'static str {
    if talent.is_some_and(|id| !skill || requested.is_some() || !(1..=paragon_coop::MAX_TALENT_ID).contains(&id)) {
        return "Invalid ability request";
    }
    let flags = effects_flags(game.world, game.tables, actor);
    if flags & FLAG_DISABLE_INPUT != 0 || (!skill && flags & FLAG_DISABLE_COMBAT != 0) {
        return "Cannot act right now";
    }
    let enemy = || locked.or_else(|| nearest_enemy(game.world, actor));
    if !skill {
        let Some(target) = enemy() else {
            return "No enemy detected within 25 m";
        };
        GuestControlled::attack(game, actor, target);
        return if locked.is_some() {
            "Attacking selected enemy"
        } else {
            "Attacking nearest enemy"
        };
    }
    let choice = match talent {
        Some(id) => learned_ability(game.world, game.tables, actor, id, None),
        None => quick_ability(game.world, game.tables, actor, requested),
    };
    let GuestAbility { slot, id, mask } = match choice {
        Ok(ability) => ability,
        Err(message) => return message,
    };
    // Using a sustained mode a second time asks its script to switch it off.
    // That order needs no enemy, even when the initial cast needed one.
    let switching_off = game.world.creature(actor).is_some_and(|c| c.modal.contains(&id));
    let target = if switching_off {
        actor
    } else if mask & ability::TARGET_HOSTILE != 0 {
        let Some(target) = enemy() else {
            return "No enemy detected within 25 m";
        };
        target
    } else if mask & ability::TARGET_SELF != 0 {
        actor
    } else if mask & ability::TARGET_FRIENDLY != 0 {
        return "Requires another ally";
    } else if mask & ability::TARGET_GROUND != 0 {
        return "Requires a ground target";
    } else {
        return "Unsupported target type";
    };
    if !switching_off && !ability::target_valid(game.world, actor, target, mask) {
        return "Invalid ability target";
    }
    let usable = match slot {
        Some(slot) => quickbar::quickslot_usable(game, actor, slot).is_ok(),
        None => gate::can_use_ability(game, actor, id, None).is_ok(),
    };
    if !usable {
        if game
            .world
            .abilities(actor)
            .is_some_and(|a| a.cooldowns().remaining(id, "") > 0.0)
        {
            return "Ability on cooldown";
        }
        return "Ability unavailable";
    }
    match explore_actions::use_ability(game, id, actor, OBJECT_INVALID, target, None) {
        explore_actions::AbilityOrder::ModeOff => "Switching off ability",
        explore_actions::AbilityOrder::Queued if target == actor => "Casting on self",
        explore_actions::AbilityOrder::Queued => "Ability queued",
        _ => "Ability unavailable",
    }
}

fn moves(w: &Rules, actor: u32) -> impl Iterator<Item = &CommandData> {
    w.orders(actor)
        .into_iter()
        .flat_map(|o| o.current.iter().chain(&o.commands))
        .filter(|c| c.kind == MOVE_TO_LOCATION && !c.is_static)
}

fn stop(world: &mut World, seat: &mut Seat) {
    let Some(walk) = seat.walk.take() else { return };
    // A local click can retarget an order in place. Check both the serial and destination.
    if moves(rules::rules(world), seat.actor)
        .any(|c| c.player_issued && c.id == walk.id && c.vectors.first() == Some(&walk.goal))
    {
        rules::with_tables(world, |game| GuestControlled::stop_walk(game, seat.actor, walk.id));
    }
}

fn steer(game: &mut Game<'_>, actor: u32, direction: Vec2, now: i64) -> Option<Walk> {
    if effects_flags(game.world, game.tables, actor) & (FLAG_DISABLE_INPUT | FLAG_MOVEMENT_DISABLED) != 0 {
        return None;
    }
    let at = game.world.place(actor)?;
    let goal = (at.position.glam() + (direction * WALK_AHEAD).extend(0.0)).core();
    let spot = Location {
        area: at.area,
        position: goal,
        facing: 0.0,
        orientation: None,
    };
    let run = game.world.party_state().run;
    follow::issue_move(game, actor, spot, run, true, 0);
    moves(game.world, actor)
        .find(|c| c.player_issued && c.vectors.first() == Some(&goal))
        .map(|c| Walk {
            id: c.id,
            goal,
            direction,
            sent_ms: now,
        })
}

fn update(world: &mut World, seat: &mut Seat, input: GuestInput) {
    let now = rules::rules(world).world_ms();
    if input.cycle_enemy || seat.target.is_some() {
        seat.target = refresh_target(rules::rules(world), seat.actor, seat.target, input.cycle_enemy);
        if input.cycle_enemy {
            seat.notice = seat
                .target
                .is_none()
                .then_some(("No enemy detected within 25 m", now + 1400));
        }
    }
    let direction = input.direction.try_normalize();
    if direction.is_none() {
        seat.wait_for_neutral = false;
        stop(world, seat);
    }
    if input.attack || input.ability {
        stop(world, seat);
        seat.wait_for_neutral = direction.is_some();
        let result = rules::with_game(world, |f| {
            act(
                &mut f.game,
                seat.actor,
                seat.target,
                input.ability,
                input.slot,
                input.talent,
            )
        })
        .unwrap_or("Waiting for the game");
        seat.notice = Some((result, now + 1400));
    } else if let Some(direction) = direction
        && !seat.wait_for_neutral
        && seat
            .walk
            .is_none_or(|walk| now - walk.sent_ms >= RETARGET_MS || walk.direction.dot(direction) < 0.98)
    {
        seat.walk = rules::with_tables(world, |game| steer(game, seat.actor, direction, now));
    }
}

fn view(world: &World, seat: &Seat, paused: bool) -> GuestView {
    let w = rules::rules(world);
    let actor = seat.actor;
    let talks = world.get_resource::<Talks>();
    let name = |id| {
        w.get(id)
            .map(|o| {
                o.name
                    .text
                    .clone()
                    .or_else(|| talks?.string(o.name.strref? as u32))
                    .unwrap_or_else(|| o.tag.clone())
            })
            .unwrap_or_default()
    };
    let status = if paused {
        "Waiting for the host to resume"
    } else {
        seat.notice
            .filter(|&(_, end)| w.world_ms() < end)
            .map_or("", |(msg, _)| msg)
    };
    GuestView {
        actor: Some(actor),
        name: name(actor),
        target: seat.target.map(name),
        hp: w.property(actor, HEALTH, PropertyValue::Current),
        max_hp: w.property(actor, HEALTH, PropertyValue::Total),
        position: w.place(actor).map_or(Vec3::ZERO, |p| to_bevy(p.position.glam())),
        status,
        paused,
    }
}

fn release(world: &mut World, mut seat: Seat, cancel_walk: bool) {
    if cancel_walk && rules::rules(world).entity_of(seat.actor) == Some(seat.entity) {
        stop(world, &mut seat);
    }
    if let Ok(mut entity) = world.get_entity_mut(seat.entity) {
        entity.remove::<GuestControlled>();
    }
}

pub(super) fn loading(world: &World) -> bool {
    !rules::has_rules(world)
        || world.contains_resource::<ActiveLoad>()
        || world.get_resource::<LoadTracker>().is_some_and(LoadTracker::is_pending)
        || world.get_resource::<LoadScreen>().is_some_and(LoadScreen::shown)
        || rules::rules(world).game_mode_controller().has_loading_request()
        || rules::rules(world).game_mode_controller().mode() == GameMode::Loading
}

/// Runs after host input and before the world pass, including during loads and disconnects.
pub(super) fn drive(world: &mut World, input: Option<GuestInput>) -> GuestView {
    let mut previous = world.remove_resource::<Seat>();
    let waiting = |status| GuestView {
        status,
        paused: true,
        ..Default::default()
    };
    let generation = world.get_resource::<rules::RulesReplaced>().map_or(0, |r| r.0);
    let loading = loading(world);
    if loading || input.is_none() || previous.as_ref().is_some_and(|s| s.generation != generation) {
        if let Some(seat) = previous.take() {
            let cancel = !loading && seat.generation == generation;
            release(world, seat, cancel);
        }
        return waiting(if input.is_none() {
            "Disconnected"
        } else {
            "Waiting for the area"
        });
    }
    let input = input.unwrap_or_default();
    let w = rules::rules(world);
    let paused = w.paused()
        || w.world_held()
        || !w.game_mode_controller().mode().is_explore_or_combat()
        || w.game_mode_controller()
            .requests()
            .iter()
            .any(|r| !r.mode.is_explore_or_combat())
        || world.get_resource::<Dialogue>().is_some_and(Dialogue::is_playing)
        || world.get_resource::<Cutscenes>().is_some_and(|c| c.playing.is_some());
    let area = selection::get_controlled_creature_area(w);
    let old = previous.as_ref().map(|s| s.actor).or(input.preferred);
    let mut blocked_switch = None;
    let next = area.and_then(|a| {
        let id = if let Some(slot) = input.companion.filter(|_| !paused) {
            match requested_companion(w, a, slot) {
                Ok(id) => id,
                Err(reason) => {
                    blocked_switch = Some(reason);
                    choose(w, a, old, false)?
                }
            }
        } else {
            let cycle = input.cycle && !paused;
            let id = choose(w, a, old, cycle)?;
            if cycle && Some(id) == old {
                blocked_switch = Some("No other companion available");
            }
            id
        };
        Some((id, w.entity_of(id)?, a))
    });
    let changed = previous
        .as_ref()
        .is_some_and(|s| Some((s.actor, s.entity, s.area)) != next);
    if changed && let Some(s) = previous.take() {
        release(world, s, true);
    }
    let Some((actor, entity, area)) = next else {
        return waiting("Waiting for a companion");
    };
    let mut seat = if let Some(previous) = previous {
        previous
    } else {
        if paused {
            return waiting("Waiting for Player 1");
        }
        world.entity_mut(entity).insert(GuestControlled);
        // The old follower may still be walking to a formation slot. Preserve other scripted orders.
        let following = moves(rules::rules(world), actor)
            .find(|c| !c.player_issued && c.flag(FLAG_FOLLOW))
            .map(|c| c.id);
        if let Some(id) = following {
            rules::with_tables(world, |game| GuestControlled::stop_walk(game, actor, id));
        }
        Seat {
            actor,
            entity,
            area,
            generation,
            target: None,
            walk: None,
            wait_for_neutral: false,
            notice: None,
        }
    };
    if paused {
        stop(world, &mut seat);
        seat.target = None;
        seat.notice = None;
    } else if input.cycle || input.companion.is_some() {
        // Never apply an attack or skill from the same packet to the wrong companion.
        if let Some(reason) = blocked_switch {
            seat.notice = Some((reason, rules::rules(world).world_ms() + 1800));
        }
    } else if !changed {
        update(world, &mut seat, input);
    }
    let result = view(world, &seat, paused);
    world.insert_resource(seat);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use paragon_core::{math::Vec3 as Position, world::state::object::ObjectType};

    fn party() -> (Rules, u32, u32, u32) {
        let mut w = Rules::default();
        let hero = w.hero();
        let area = w.add(ObjectType::Area, "area", "", w.module(), Position::ZERO);
        w.put_in_area(hero, area);
        w.store_property(hero, HEALTH, PropertyValue::Current, 20.0);
        let [a, b] = ["A", "B"].map(|tag| {
            let id = w.add(ObjectType::Creature, tag, "", area, Position::new(1.0, 2.0, 3.0));
            w.store_property(id, HEALTH, PropertyValue::Current, 15.0);
            membership::set_follower_state(&mut w, id, membership::ACTIVE);
            id
        });
        (w, hero, a, b)
    }

    fn tick(w: &mut Rules) -> GuestView {
        drive(w.ecs_mut(), Some(GuestInput::default()))
    }

    #[test]
    fn guest_cycles_and_yields_to_host_without_changing_party_or_selection() {
        let (mut w, hero, a, b) = party();
        let first = tick(&mut w);
        assert_eq!(first.actor, Some(a));
        assert_eq!(first.position, Vec3::new(1.0, 3.0, -2.0));
        assert_eq!(first.hp, 15.0);
        assert!(GuestControlled::owns(&w, a));
        assert_eq!(guest_focus(&w), Some(w.place(a).unwrap().position));
        let cycle = GuestInput {
            cycle: true,
            ..Default::default()
        };
        assert_eq!(drive(w.ecs_mut(), Some(cycle)).actor, Some(b));
        assert!(!GuestControlled::owns(&w, a));
        assert!(GuestControlled::owns(&w, b));
        assert_eq!(w.party_state().selection.ids(), &[hero]);
        selection::set_selection(&mut w, b, false);
        assert_eq!(tick(&mut w).actor, Some(a));
        assert_eq!(w.party_state().selection.ids(), &[b]);
        selection::set_selection_list(&mut w, &[b, a], true);
        assert!(tick(&mut w).actor.is_none());
        assert!(guest_focus(&w).is_none());
        assert_eq!(w.party_state().selection.ids(), &[b, a]);
        assert_eq!(membership::members(&w), [hero, a, b]);
    }

    #[test]
    fn portrait_switch_uses_native_slots_and_keeps_the_host_selection() {
        let (mut w, hero, a, b) = party();
        let press = |w: &mut Rules, slot| {
            drive(
                w.ecs_mut(),
                Some(GuestInput {
                    companion: Some(slot),
                    ..Default::default()
                }),
            )
        };
        assert_eq!(tick(&mut w).actor, Some(a));
        assert_eq!(press(&mut w, 3).actor, Some(b));
        assert!(!GuestControlled::owns(&w, a));
        assert!(GuestControlled::owns(&w, b));
        assert_eq!(press(&mut w, 1).status, "Player 1 controls the hero");
        assert_eq!(press(&mut w, 4).status, "Party slot is empty");
        assert_eq!(tick(&mut w).actor, Some(b));
        assert_eq!(w.party_state().selection.ids(), &[hero]);
        selection::set_selection(&mut w, a, false);
        assert_eq!(press(&mut w, 2).status, "Selected by Player 1");
        let cycle = GuestInput {
            cycle: true,
            ..Default::default()
        };
        assert_eq!(drive(w.ecs_mut(), Some(cycle)).status, "No other companion available");
        assert_eq!(w.party_state().selection.ids(), &[a]);
        selection::set_selection(&mut w, hero, false);
        w.set_paused(true, true);
        assert_eq!(press(&mut w, 2).actor, Some(b));
        w.set_paused(false, true);
        assert_eq!(tick(&mut w).actor, Some(b));
        assert_eq!(press(&mut w, 2).actor, Some(a));
        w.store_property(b, HEALTH, PropertyValue::Current, 0.0);
        assert_eq!(press(&mut w, 3).status, "Companion unavailable");
        assert_eq!(tick(&mut w).actor, Some(a));
    }

    #[test]
    fn restore_a_companion_after_refresh_only_if_still_available() {
        let (mut w, hero, first, second) = party();
        let resume = GuestInput {
            preferred: Some(second),
            ..Default::default()
        };
        assert_eq!(drive(w.ecs_mut(), Some(resume)).actor, Some(second));
        drive(w.ecs_mut(), None);
        w.store_property(second, HEALTH, PropertyValue::Current, 0.0);
        assert_eq!(drive(w.ecs_mut(), Some(resume)).actor, Some(first));
        assert_eq!(w.party_state().selection.ids(), &[hero]);
    }

    #[test]
    fn no_dead_inactive_removed_or_other_area_companions() {
        let (mut w, _, a, b) = party();
        w.store_property(a, HEALTH, PropertyValue::Current, 0.0);
        assert_eq!(tick(&mut w).actor, Some(b));
        w.creature_mut(b).unwrap().control.controllable = false;
        assert!(tick(&mut w).actor.is_none());
        w.creature_mut(b).unwrap().control.controllable = true;
        let area = w.place(b).unwrap().area;
        w.place_mut(b).unwrap().area = OBJECT_INVALID;
        assert!(tick(&mut w).actor.is_none());
        w.place_mut(b).unwrap().area = area;
        membership::set_follower_state(&mut w, b, membership::AVAILABLE);
        assert!(tick(&mut w).actor.is_none());
    }

    #[test]
    fn movement_uses_a_bounded_player_order_and_stops_on_release_or_disconnect() {
        let (mut w, hero, a, _) = party();
        let movement = GuestInput {
            direction: Vec2::new(300.0, 400.0),
            ..Default::default()
        };
        drive(w.ecs_mut(), Some(movement));
        let walk = moves(&w, a).next().unwrap();
        assert!(walk.player_issued);
        assert!(walk.vectors[0].distance(Position::new(2.5, 4.0, 3.0)) < 0.001);
        assert!(moves(&w, hero).next().is_none());
        tick(&mut w);
        assert!(moves(&w, a).next().is_none());
        drive(w.ecs_mut(), Some(movement));
        drive(w.ecs_mut(), None);
        assert!(!GuestControlled::owns(&w, a));
        assert!(moves(&w, a).next().is_none());
        assert!(w.party_state().membership.record(a).unwrap().follows_leader);
        assert!(w.creature(a).unwrap().tactics.as_ref().unwrap().party_ai());
    }

    #[test]
    fn dialogue_pause_and_reload_do_not_replay_guest_input() {
        let (mut w, _, a, _) = party();
        let input = GuestInput {
            direction: Vec2::X,
            cycle: true,
            attack: true,
            ..Default::default()
        };
        assert_eq!(tick(&mut w).actor, Some(a));
        w.game_mode_controller_mut().set_mode_for_test(GameMode::Dialog);
        let paused = drive(w.ecs_mut(), Some(input));
        assert_eq!(paused.actor, Some(a));
        assert!(guest_focus(&w).is_none());
        assert!(paused.paused);
        assert!(w.orders(a).unwrap().commands.is_empty());
        w.game_mode_controller_mut().set_mode_for_test(GameMode::Explore);
        w.set_paused(true, true);
        assert!(drive(w.ecs_mut(), Some(input)).paused);
        w.set_paused(false, true);
        assert!(!tick(&mut w).paused);
        assert!(w.orders(a).unwrap().commands.is_empty());
        w.ecs_mut().insert_resource(rules::RulesReplaced(1));
        assert!(drive(w.ecs_mut(), Some(input)).actor.is_none());
        assert!(!GuestControlled::owns(&w, a));
        assert_eq!(tick(&mut w).actor, Some(a));
        w.game_mode_controller_mut().set_mode_for_test(GameMode::Loading);
        assert!(drive(w.ecs_mut(), Some(input)).actor.is_none());
        assert!(!GuestControlled::owns(&w, a));
    }

    #[test]
    fn target_lock_expires_on_pause_or_companion_change() {
        let (mut w, _, a, b) = party();
        let area = w.place(a).unwrap().area;
        let enemy = w.add(ObjectType::Creature, "enemy", "", area, Position::ZERO);
        assert_eq!(tick(&mut w).actor, Some(a));
        w.ecs_mut().resource_mut::<Seat>().target = Some(enemy);
        w.set_paused(true, true);
        assert!(tick(&mut w).target.is_none());
        w.set_paused(false, true);
        w.ecs_mut().resource_mut::<Seat>().target = Some(enemy);
        let changed = drive(
            w.ecs_mut(),
            Some(GuestInput {
                cycle: true,
                ..Default::default()
            }),
        );
        assert_eq!(changed.actor, Some(b));
        assert!(changed.target.is_none());
    }

    #[test]
    fn guest_can_cast_on_self_without_an_enemy_and_without_changing_the_host() {
        for id in [1, 2, 7] {
            let (mut w, hero, actor, _) = party();
            let mut game = ability_game(&mut w, actor);
            assert_eq!(act(&mut game, actor, None, true, Some(id), None), "Casting on self");
            let order = game.world.orders(actor).unwrap().commands.front().unwrap();
            assert_eq!(order.kind, paragon_core::game::commands::USE_ABILITY);
            assert_eq!(order.ints, [i32::from(id)]);
            assert_eq!(order.objects, [actor, OBJECT_INVALID]);
            assert!(order.player_issued);
            assert!(game.world.orders(hero).unwrap().commands.is_empty());
            assert_eq!(game.world.party_state().selection.ids(), &[hero]);
        }
    }

    struct AbilityData;

    impl Data for AbilityData {
        fn m2da_int(&self, table: i32, column: &str, id: i32, _: &str) -> Option<i32> {
            if table != abi_base::ID {
                return None;
            }
            match (column, id) {
                ("AbilityType", 1) => Some(1),
                ("AbilityType", 10) => Some(ability::ITEM_TYPE),
                ("AbilityType", _) => Some(2),
                ("TargetType", 2) => Some(ability::TARGET_SELF | ability::TARGET_FRIENDLY),
                ("TargetType", 3) => Some(ability::TARGET_HOSTILE),
                ("TargetType", 4) => Some(ability::TARGET_FRIENDLY),
                ("TargetType", 5) => Some(ability::TARGET_GROUND),
                ("TargetType", _) => Some(ability::TARGET_SELF),
                ("UseType", 1) => Some(4),
                ("UseType", 6) => Some(3),
                ("UseType", 7) => Some(2),
                ("UseType", _) => Some(1),
                ("ProcessWithEvent", 8) => Some(101),
                _ => None,
            }
        }
    }

    fn ability_game(w: &mut Rules, actor: u32) -> Game<'_> {
        use paragon_core::game::abilities::giving::{Acquisition, add_ability};
        let mut game = Game::bare(w);
        game.tables = &AbilityData;
        for id in 1..=8 {
            assert!(add_ability(&mut game, actor, id, None, Acquisition::FromSave));
        }
        let bar = game.world.interface_mut().quickbars.entry(actor).or_default();
        for id in 1..=9 {
            bar.slots
                .insert((bar.current, id - 1), quickbar::QuickSlot::ability(id));
        }
        game
    }

    #[test]
    fn guest_book_requests_require_a_learned_usable_talent_or_spell_but_no_slot() {
        for id in [1, 2] {
            let (mut w, hero, actor, _) = party();
            let mut game = ability_game(&mut w, actor);
            game.world.interface_mut().quickbars.remove(&actor);
            for (talent, message) in [
                (0, "Invalid ability request"),
                (paragon_coop::MAX_TALENT_ID + 1, "Invalid ability request"),
                (3, "No enemy detected within 25 m"),
                (6, "Passive ability"),
                (8, "Unsupported ability"),
                (9, "Ability unavailable"),
                (10, "Guest cannot use items"),
            ] {
                assert_eq!(act(&mut game, actor, None, true, None, Some(talent)), message);
            }
            assert_eq!(
                act(&mut game, actor, None, false, None, Some(id)),
                "Invalid ability request"
            );
            assert_eq!(
                act(&mut game, actor, None, true, Some(1), Some(id)),
                "Invalid ability request"
            );
            assert!(game.world.abilities_mut(actor).unwrap().cooldowns_mut().set(7, "", 3.0));
            assert_eq!(act(&mut game, actor, None, true, None, Some(7)), "Ability on cooldown");
            assert!(game.world.orders(actor).unwrap().commands.is_empty());
            assert_eq!(act(&mut game, actor, None, true, None, Some(id)), "Casting on self");
            let order = game.world.orders(actor).unwrap().commands.front().unwrap();
            assert_eq!(order.kind, paragon_core::game::commands::USE_ABILITY);
            assert_eq!(order.ints, [id]);
            assert_eq!(order.objects, [actor, OBJECT_INVALID]);
            assert!(game.world.orders(hero).unwrap().commands.is_empty());
            assert_eq!(game.world.party_state().selection.ids(), &[hero]);
        }
    }

    #[test]
    fn guest_ability_checks_the_requested_slot_before_looking_for_an_enemy() {
        let (mut w, _, actor, _) = party();
        let mut game = ability_game(&mut w, actor);
        assert_eq!(quick_ability(game.world, game.tables, actor, None).unwrap().id, 3);
        for (requested, message) in [
            (None, "No enemy detected within 25 m"),
            (Some(3), "No enemy detected within 25 m"),
            (Some(4), "Requires another ally"),
            (Some(5), "Requires a ground target"),
            (Some(6), "Passive ability"),
            (Some(8), "Unsupported ability"),
            (Some(9), "Ability unavailable"),
            (Some(10), "Empty quickbar slot"),
            (Some(11), "Invalid quickbar slot"),
        ] {
            assert_eq!(act(&mut game, actor, None, true, requested, None), message);
        }
        assert!(game.world.abilities_mut(actor).unwrap().cooldowns_mut().set(1, "", 3.0));
        assert_eq!(act(&mut game, actor, None, true, Some(1), None), "Ability on cooldown");
        let bar = game.world.interface_mut().quickbars.get_mut(&actor).unwrap();
        bar.slots.get_mut(&(bar.current, 0)).unwrap().tag = "item".into();
        assert_eq!(
            act(&mut game, actor, None, true, Some(1), None),
            "Guest cannot use items"
        );
        assert!(game.world.orders(actor).unwrap().commands.is_empty());
        combat::modal::set_modal_ability(&mut game, actor, 7, true, true);
        assert_eq!(
            act(&mut game, actor, None, true, Some(7), None),
            "Switching off ability"
        );
    }

    #[test]
    fn attack_targets_only_a_living_perceived_enemy_in_reach_and_leaves_host_orders_alone() {
        let (mut w, hero, actor, friend) = party();
        let area = w.place(actor).unwrap().area;
        let [near, far, outside] = [3.0, 7.0, 30.0].map(|x| {
            let id = w.add(ObjectType::Creature, "enemy", "", area, Position::new(x, 2.0, 3.0));
            w.store_property(id, HEALTH, PropertyValue::Current, 15.0);
            w.set_group_id(id, 1);
            id
        });
        w.set_group_hostility(0, 1, 1);
        assert_eq!(nearest_enemy(&w, actor), None);
        let seen = [friend, outside, far, near];
        let cycle = |w: &Rules, old| cycle_hostile(w, actor, seen.into_iter(), old);
        assert_eq!(cycle(&w, None), Some(near));
        assert_eq!(cycle(&w, Some(near)), Some(far));
        assert_eq!(cycle(&w, Some(far)), Some(near));
        assert_eq!(refresh_target(&w, actor, Some(far), false), None);
        w.store_property(near, HEALTH, PropertyValue::Current, 0.0);
        assert_eq!(cycle(&w, Some(near)), Some(far));
        w.creature_mut(far).unwrap().concealment.stealth_mode = 1;
        assert_eq!(cycle(&w, Some(far)), None);
        w.creature_mut(far).unwrap().concealment.stealth_mode = 0;
        tick(&mut w);
        rules::with_tables(w.ecs_mut(), |game| GuestControlled::attack(game, actor, far));
        assert_eq!(w.creature(actor).unwrap().combat.attack_target(), Some(far));
        let order = w.orders(actor).unwrap().commands.front().unwrap();
        assert_eq!(order.kind, paragon_core::game::commands::ATTACK);
        assert_eq!(order.objects, [far]);
        assert!(order.player_issued);
        assert!(w.orders(hero).unwrap().commands.is_empty());
        assert_eq!(w.party_state().selection.ids(), &[hero]);
    }
}
