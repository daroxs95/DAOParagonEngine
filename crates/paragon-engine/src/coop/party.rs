//! Each guest drives a group of existing companions through the game's own player orders. The game,
//! including pathfinding, perception, script events and ability costs, stays on the host.

use bevy::prelude::*;
use paragon_coop::{AimPick, Input};
use paragon_core::gui::explore_targeting::{self as targeting, CursorPick, Order, PerformAbility};
use paragon_core::input::aim::{Aim, CursorTarget};
use paragon_core::{
    ai::in_way::FLAG_FOLLOW,
    game::{
        Game,
        abilities::gate,
        combat::{self, HEALTH, ability},
        commands::{CommandData, Location, MOVE_TO_LOCATION},
        effects::{FLAG_DISABLE_INPUT, FLAG_MOVEMENT_DISABLED, queries::effects_flags},
        party::{GuestControlled, follow, membership, selection},
    },
    gui::{GameMode, explore_actions},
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
    /// Host-only memory of the selected group before a refresh. Never read from the wire.
    pub preferred: [Option<u32>; 4],
    /// Camera-relative keys already rotated into game XY. Never a position supplied by a peer.
    pub direction: Vec2,
    pub cycle: bool,
    pub companion: Option<u8>,
    pub cycle_enemy: bool,
    pub action: Input,
}

#[derive(Clone, Default)]
pub(super) struct GuestView {
    pub actor: Option<u32>,
    pub selection: Vec<u32>,
    /// Feet in Bevy world coordinates.
    pub position: Vec3,
    pub name: String,
    pub target: Option<String>,
    pub hp: f32,
    pub max_hp: f32,
    pub status: &'static str,
    pub paused: bool,
    pub tactical_pause: bool,
    pub aim: Option<(u32, i32)>,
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

struct Member {
    actor: u32,
    entity: Entity,
    walk: Option<Walk>,
}

#[derive(Resource, Default)]
struct Seats(std::collections::BTreeMap<u64, Seat>);

struct Seat {
    /// Always nonempty. The first member owns the camera, quickbar and targeting cursor.
    members: Vec<Member>,
    area: u32,
    generation: u32,
    target: Option<u32>,
    aim: Option<Aim>,
    // Holding a direction across an attack must not immediately replace the order with a move.
    wait_for_neutral: bool,
    notice: Option<(&'static str, i64)>,
}

impl Seat {
    fn primary(&self) -> u32 {
        self.members[0].actor
    }

    fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.members.iter().map(|member| member.actor)
    }
}

pub(crate) fn owner(world: &World, actor: u32) -> Option<u64> {
    if !rules::has_rules(world) {
        return None;
    }
    GuestControlled::owner(rules::rules(world), actor)
}

fn available(w: &Rules, peer: u64, id: u32, area: u32) -> bool {
    let party = w.party_state();
    id != selection::controlled(party)
        && !party.selection.ids().contains(&id)
        && owner(w.ecs(), id).is_none_or(|other| other == peer)
        && w.activity(id).is_some_and(|a| a.is_active() && !a.destroy_pending)
        && w.creature(id).is_some_and(|c| c.control.controllable)
        && !w.creature_dead(id)
        && w.place(id)
            .is_some_and(|p| p.area == area && p.position.glam().is_finite())
}

/// A WASD goal only steers the walker. It is not a clicked destination to mark on the ground.
pub(super) fn steering(world: &World, actor: u32) -> bool {
    world.get_resource::<Seats>().is_some_and(|seats| {
        seats
            .0
            .values()
            .any(|seat| seat.members.iter().any(|m| m.actor == actor && m.walk.is_some()))
    })
}

/// Keep models and AI near every guest camera live, except during story scenes.
pub(crate) fn guest_foci(w: &Rules) -> Vec<paragon_core::math::Vec3> {
    let Some(seats) = w.ecs().get_resource::<Seats>() else {
        return Vec::new();
    };
    if !w.game_mode_controller().mode().is_explore_or_combat() {
        return Vec::new();
    }
    seats
        .0
        .iter()
        .filter_map(|(&peer, seat)| {
            let actor = seat.primary();
            (owner(w.ecs(), actor) == Some(peer)).then_some(())?;
            Some(w.place(actor)?.position)
        })
        .collect()
}

/// Re-check the active roster every frame. A host selection (including multi-select) wins.
fn choose(w: &Rules, peer: u64, area: u32, previous: Option<u32>, cycle: bool) -> Option<u32> {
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
        .find(|&id| available(w, peer, id, area))
}

/// Resolve the same party bar as the native portrait strip, then check ownership here.
fn requested_companion(w: &Rules, peer: u64, area: u32, slot: u8) -> Result<u32, &'static str> {
    let bar = paragon_core::game::party::party_bar::party_bar(w);
    let Some(&id) = slot.checked_sub(1).and_then(|i| bar.members.get(usize::from(i))) else {
        return Err("Party slot is empty");
    };
    let party = w.party_state();
    if id == selection::controlled(party) || party.selection.ids().contains(&id) {
        return Err("Selected by Player 1");
    }
    if owner(w.ecs(), id).is_some_and(|other| other != peer) {
        return Err("Selected by another guest");
    }
    if !party.membership.active().contains(&id) || !available(w, peer, id, area) {
        return Err("Companion unavailable");
    }
    Ok(id)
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

/// The network carries a slot or a book selection, never an item or a script.
/// Resolve both against this companion on the authoritative copy of the game.
fn source(w: &Rules, data: &dyn Data, actor: u32, input: Input) -> Result<(i32, u32), &'static str> {
    let (id, item) = if let Some(id) = input.talent {
        if input.slot.is_some() || !matches!(abi_base::ability_type(data, id), Some(1 | 2)) {
            return Err("Invalid ability request");
        }
        (id, OBJECT_INVALID)
    } else {
        let bar = w.interface().quickbars.get(&actor).ok_or("No quickbar available")?;
        let key = input
            .slot
            .filter(|key| (1..=paragon_coop::QUICKSLOTS).contains(key))
            .ok_or("Invalid quickbar slot")?;
        let entry = bar
            .slots
            .get(&(bar.current, i32::from(key) - 1))
            .ok_or("Empty quickbar slot")?;
        let item = entry.item(w, actor);
        if entry.is_item() && item == OBJECT_INVALID {
            return Err("Item unavailable");
        }
        (entry.ability, item)
    };
    if !(1..=paragon_coop::MAX_TALENT_ID).contains(&id)
        || (item == OBJECT_INVALID
            && (!w.abilities(actor).is_some_and(|a| a.holds(id))
                || abi_base::ability_type(data, id) == Some(ability::ITEM_TYPE)))
    {
        return Err("Ability unavailable");
    }
    if abi_base::use_type(data, id) == Some(3) {
        return Err("Passive ability");
    }
    // ProcessWithEvent opens the single local crafting UI on the campaign machine.
    if abi_base::process_with_event(data, id) != 0 {
        return Err("Player 1 handles crafting");
    }
    Ok((id, item))
}

#[derive(Resource, Default)]
struct AimSequence(u32);

/// Player 1's InputState owns the primary cursor. Keep the companion's native
/// cursor separate, even when both players aim at the same time.
fn begin_aim(game: &mut Game<'_>, actor: u32, id: i32, item: u32, mask: i32) -> Option<Aim> {
    let data = game.tables;
    let cell = |table, row, column: &str| {
        data.m2da_float(table, column, row, "")
            .or_else(|| data.m2da_int(table, column, row, "").map(|v| v as f32))
    };
    let mut cursor = CursorTarget::default();
    cursor.begin_targeting(game.world.interface_mut(), &cell, id, actor, item, mask);
    let mut aim = cursor.aim()?.clone();
    let mut seq = game.world.ecs_mut().get_resource_or_init::<AimSequence>();
    seq.0 = seq.0.wrapping_add(1).max(1);
    aim.generation = seq.0;
    Some(aim)
}

fn in_scene(w: &Rules, actor: u32, target: u32) -> bool {
    w.place(actor)
        .zip(w.place(target))
        .is_some_and(|(a, t)| a.area == t.area)
        && w.activity(target).is_some_and(|a| a.is_active() && !a.destroy_pending)
        && (w.creature(target).is_some() || w.placeable(target).is_some())
}

/// Both move clicks and aimed points are rechecked against the host's walkable
/// surface. Preserve the native aim point and snap move orders to the ground.
fn ground_pick(w: &Rules, at: [f32; 3]) -> Option<[f32; 3]> {
    if !at.iter().all(|n| n.abs() <= 1_000_000.) {
        return None;
    }
    let hit = w
        .ecs()
        .get_resource::<crate::movement::ground::Ground>()?
        .ground_height(at)?;
    ((hit.point[2] - at[2]).abs() <= 1.).then_some(hit.point)
}

fn queue(game: &mut Game<'_>, caster: u32, id: i32, item: u32, pick: CursorPick) -> &'static str {
    let (target, point) = match pick {
        CursorPick::Object(id) => (id, None),
        CursorPick::Point(p) => (OBJECT_INVALID, Some(p)),
    };
    // Same order as game_mode_explore_use_ability, but ending this aim must not
    // also end the primary player's cursor.
    match explore_actions::use_ability(game, id, caster, item, target, point) {
        explore_actions::AbilityOrder::Nothing => "Ability unavailable",
        _ => "",
    }
}

fn pick_aim(
    game: &mut Game<'_>,
    actor: u32,
    pending: &mut Option<Aim>,
    generation: u32,
    pick: AimPick,
) -> &'static str {
    let Some(aim) = pending
        .as_ref()
        .filter(|a| a.generation == generation && a.caster == actor)
    else {
        return "";
    };
    let (object, point) = match pick {
        AimPick::Cancel => {
            *pending = None;
            return "";
        }
        AimPick::Object(id) if in_scene(game.world, actor, id) => (Some(id), None),
        AimPick::Point(at) => {
            let walkable = ground_pick(game.world, at).is_some();
            if !targeting::aim_record_valid(aim.target_type, targeting::Pointed::Ground { walkable }) {
                return "";
            }
            (None, Some(Vec3::from_array(at).core()))
        }
        _ => return "",
    };
    let Some(chosen) = targeting::perform_ability_on_target_for_caster(
        game.world,
        aim.target_type,
        aim.shape,
        actor,
        aim.reach,
        None,
        object,
        point,
    ) else {
        return "";
    };
    let aim = pending.take().unwrap();
    let tag = game.world.get(aim.item).map(|o| o.tag.clone());
    if aim.item != OBJECT_INVALID {
        if tag
            .as_deref()
            .and_then(|tag| ability::find_ability_item(game.world, actor, aim.ability, tag, true))
            != Some(aim.item)
        {
            return "Item unavailable";
        }
    } else if !game.world.abilities(actor).is_some_and(|a| a.holds(aim.ability)) {
        return "Ability unavailable";
    }
    if gate::can_use_ability(game, actor, aim.ability, tag.as_deref()).is_err() {
        return "Ability unavailable";
    }
    queue(game, actor, aim.ability, aim.item, chosen)
}

#[cfg(test)]
fn act(game: &mut Game<'_>, actor: u32, locked: Option<u32>, pending: &mut Option<Aim>, input: Input) -> &'static str {
    // The test driver uses connection 1, including attempts on an unclaimed actor.
    group_action(game, 1, &[actor], locked, pending, input)
}

fn group_action(
    game: &mut Game<'_>,
    peer: u64,
    selected: &[u32],
    locked: Option<u32>,
    pending: &mut Option<Aim>,
    input: Input,
) -> &'static str {
    let Some(&actor) = selected.first() else { return "" };
    // A click sampled before a companion switch must never transfer to a new caster.
    if input.caster != Some(actor) {
        return "";
    }
    let Some(group) = selection::OrderGroup::for_peer(game.world, peer, selected) else {
        return "";
    };
    if let Some(at) = input.walk {
        if let Some(point) = ground_pick(game.world, at) {
            follow::move_click_for(game, Vec3::from_array(point).core(), &group);
        }
        return "";
    }
    if let Some((generation, pick)) = input.pick {
        return pick_aim(game, actor, pending, generation, pick);
    }
    if input.attack || input.interact.is_some() {
        let target = if input.attack {
            input.attack_target
        } else {
            input.interact
        };
        // The campaign's controlled character is never a companion click target.
        // Ally spell picks use the native targeting rules above.
        if let Some(target) = target.filter(|&target| {
            target != selection::controlled(game.world.party_state()) && in_scene(game.world, actor, target)
        }) && explore_actions::perform_primary_action_for(game, target, &group, input.attack)
        {
            *pending = None;
        }
        return "";
    }

    if !input.ability {
        return "";
    }
    let (id, item) = match source(game.world, game.tables, actor, input) {
        Ok(source) => source,
        Err(message) => return message,
    };
    match targeting::handle_message_perform_ability_for_caster(game, id, actor, item, input.force_self, locked) {
        PerformAbility::Allowed {
            order: Order::Use(target),
            ..
        } => {
            *pending = None;
            queue(game, actor, id, item, CursorPick::Object(target))
        }
        PerformAbility::Allowed {
            order: Order::Begin,
            target_type,
        } => {
            *pending = begin_aim(game, actor, id, item, target_type);
            ""
        }
        PerformAbility::Refused(_)
            if game
                .world
                .abilities(actor)
                .is_some_and(|a| a.cooldowns().remaining(id, "") > 0.) =>
        {
            "Ability on cooldown"
        }
        PerformAbility::Refused(_) => "Ability unavailable",
        _ => "",
    }
}

fn moves(w: &Rules, actor: u32) -> impl Iterator<Item = &CommandData> {
    w.orders(actor)
        .into_iter()
        .flat_map(|o| o.current.iter().chain(&o.commands))
        .filter(|c| c.kind == MOVE_TO_LOCATION && !c.is_static)
}

fn stop(world: &mut World, seat: &mut Seat) {
    for member in &mut seat.members {
        stop_member(world, member);
    }
}

fn stop_member(world: &mut World, member: &mut Member) {
    let Some(walk) = member.walk.take() else { return };
    // A local click can retarget an order in place. Check both the serial and destination.
    if rules::rules(world).entity_of(member.actor) == Some(member.entity)
        && moves(rules::rules(world), member.actor)
            .any(|c| c.player_issued && c.id == walk.id && c.vectors.first() == Some(&walk.goal))
    {
        rules::with_tables(world, |game| GuestControlled::stop_walk(game, member.actor, walk.id));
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

fn update(world: &mut World, peer: u64, seat: &mut Seat, input: GuestInput) {
    let now = rules::rules(world).world_ms();
    let actor = seat.primary();
    if input.cycle_enemy || seat.target.is_some() {
        seat.target = refresh_target(rules::rules(world), actor, seat.target, input.cycle_enemy);
        if input.cycle_enemy {
            seat.notice = None;
        }
    }
    let direction = (!rules::rules(world).paused())
        .then(|| input.direction.try_normalize())
        .flatten();
    if direction.is_none() {
        seat.wait_for_neutral = false;
        stop(world, seat);
    }
    let action = input.action;
    if seat
        .aim
        .as_ref()
        .is_some_and(|aim| rules::with_tables(world, |game| ability::usable(game, actor, aim.ability).is_err()))
    {
        seat.aim = None;
    }
    if (action.attack || action.ability || action.pick.is_some() || action.interact.is_some() || action.walk.is_some())
        && action.caster == Some(actor)
    {
        stop(world, seat);
        seat.wait_for_neutral = direction.is_some();
        let selected = seat.ids().collect::<Vec<_>>();
        let result = rules::with_game(world, |f| {
            group_action(&mut f.game, peer, &selected, seat.target, &mut seat.aim, action)
        })
        .unwrap_or("");
        seat.notice = (!result.is_empty()).then_some((result, now + 1400));
    } else if let Some(direction) = direction
        && !seat.wait_for_neutral
    {
        for member in &mut seat.members {
            if member
                .walk
                .is_none_or(|walk| now - walk.sent_ms >= RETARGET_MS || walk.direction.dot(direction) < 0.98)
            {
                member.walk = rules::with_tables(world, |game| steer(game, member.actor, direction, now));
            }
        }
    }
}

fn orders_blocked(world: &World) -> bool {
    let w = rules::rules(world);
    // Tactical pause still accepts orders. A menu, dialogue, scripted pause,
    // checkpoint or cutscene belongs to the campaign and cannot be bypassed.
    (w.paused() && !w.user_paused())
        || w.world_held()
        || !w.game_mode_controller().mode().is_explore_or_combat()
        || w.game_mode_controller()
            .requests()
            .iter()
            .any(|r| !r.mode.is_explore_or_combat())
        || world.get_resource::<Dialogue>().is_some_and(Dialogue::is_playing)
        || world.get_resource::<Cutscenes>().is_some_and(|c| c.playing.is_some())
}

/// A later peer can pause or resume after this view was built. Sample the
/// shared simulation again after all peers' orders, just before publication.
pub(super) fn refresh_pause(world: &World, guest: &mut GuestView) {
    if guest.actor.is_none() {
        return;
    }
    let w = rules::rules(world);
    let blocked = orders_blocked(world);
    guest.paused = blocked || w.paused();
    guest.tactical_pause = !blocked && w.paused() && w.user_paused();
    if blocked {
        guest.status = "Waiting for the host to resume";
    }
}

fn view(world: &World, seat: &Seat) -> GuestView {
    let w = rules::rules(world);
    let actor = seat.primary();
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
    let mut guest = GuestView {
        actor: Some(actor),
        selection: seat.ids().collect(),
        name: name(actor),
        target: seat.target.map(name),
        hp: w.property(actor, HEALTH, PropertyValue::Current),
        max_hp: w.property(actor, HEALTH, PropertyValue::Total),
        position: w.place(actor).map_or(Vec3::ZERO, |p| to_bevy(p.position.glam())),
        status: seat
            .notice
            .filter(|&(_, end)| w.world_ms() < end)
            .map_or("", |(msg, _)| msg),
        aim: seat.aim.as_ref().map(|aim| (aim.generation, aim.ability)),
        ..Default::default()
    };
    refresh_pause(world, &mut guest);
    guest
}

fn release_member(world: &mut World, peer: u64, mut member: Member, cancel_walk: bool) {
    // A replacement world may reuse entity and object IDs. An old seat must
    // never detach the marker or cancel a walk claimed by a new peer.
    if world
        .get::<GuestControlled>(member.entity)
        .is_none_or(|owner| owner.0 != peer)
    {
        return;
    }
    if cancel_walk {
        stop_member(world, &mut member);
    }
    if let Ok(mut entity) = world.get_entity_mut(member.entity) {
        entity.remove::<GuestControlled>();
    }
}

fn release(world: &mut World, peer: u64, seat: Seat, cancel_walk: bool) {
    for member in seat.members {
        release_member(world, peer, member, cancel_walk);
    }
}

fn claim(world: &mut World, peer: u64, actor: u32, entity: Entity) -> Member {
    world.entity_mut(entity).insert(GuestControlled(peer));
    // The old follower may still be walking to a formation slot. Preserve other scripted orders.
    let following = moves(rules::rules(world), actor)
        .find(|c| !c.player_issued && c.flag(FLAG_FOLLOW))
        .map(|c| c.id);
    if let Some(id) = following {
        rules::with_tables(world, |game| GuestControlled::stop_walk(game, actor, id));
    }
    Member {
        actor,
        entity,
        walk: None,
    }
}

/// Resolve against the host's roster every frame. Keep the primary if it is still selected,
/// and promote a surviving group member before falling back to the next free companion.
fn resolve_group(
    w: &Rules,
    peer: u64,
    area: u32,
    previous: Option<&Seat>,
    input: GuestInput,
    paused: bool,
) -> (Vec<u32>, Option<&'static str>) {
    let mut ids = previous.map_or_else(
        || input.preferred.into_iter().flatten().collect::<Vec<_>>(),
        |seat| seat.ids().collect(),
    );
    let old = ids.first().copied();
    ids.retain(|&id| w.party_state().membership.active().contains(&id) && available(w, peer, id, area));
    if ids.is_empty() {
        ids.extend(choose(w, peer, area, old, false));
    }
    if paused {
        return (ids, None);
    }
    if let Some(slot) = input.companion {
        return match requested_companion(w, peer, area, slot) {
            Ok(id) if input.action.inclusive => {
                if let Some(index) = ids.iter().position(|&selected| selected == id) {
                    if ids.len() > 1 {
                        ids.remove(index);
                    }
                } else if ids.len() < 4 {
                    ids.push(id);
                }
                (ids, None)
            }
            Ok(id) => (vec![id], None),
            Err(reason) => (ids, Some(reason)),
        };
    }
    if input.cycle {
        let next = choose(w, peer, area, old, true);
        let reason = (next == old).then_some("No other companion available");
        return (next.into_iter().collect(), reason);
    }
    let Some(mask) = input.action.selection.or(input.action.toggle_all.then_some(0b1111)) else {
        return (ids, None);
    };
    let mut selected = Vec::with_capacity(4);
    let mut blocked = None;
    for slot in 1..=4 {
        if mask & (1 << (slot - 1)) == 0 {
            continue;
        }
        match requested_companion(w, peer, area, slot) {
            Ok(id) if !selected.contains(&id) => selected.push(id),
            Err(reason) => {
                blocked.get_or_insert(reason);
            }
            _ => {}
        }
    }
    if selected.is_empty() {
        return (ids, blocked);
    }
    if input.action.inclusive {
        for id in selected {
            if !ids.contains(&id) && ids.len() < 4 {
                ids.push(id);
            }
        }
        return (ids, None);
    }
    if input.action.toggle_all && ids.len() == selected.len() && ids.iter().all(|id| selected.contains(id)) {
        ids.truncate(1);
        return (ids, None);
    }
    if let Some(primary) = ids.first()
        && let Some(index) = selected.iter().position(|id| id == primary)
    {
        selected[..=index].rotate_right(1);
    }
    (selected, None)
}

pub(super) fn loading(world: &World) -> bool {
    !rules::has_rules(world)
        || world.contains_resource::<ActiveLoad>()
        || world.get_resource::<LoadTracker>().is_some_and(LoadTracker::is_pending)
        || world.get_resource::<LoadScreen>().is_some_and(LoadScreen::shown)
        || rules::rules(world).game_mode_controller().has_loading_request()
        || rules::rules(world).game_mode_controller().mode() == GameMode::Loading
}

pub(super) fn release_all(world: &mut World) {
    let Some(seats) = world.remove_resource::<Seats>() else {
        return;
    };
    let generation = world.get_resource::<rules::RulesReplaced>().map_or(0, |r| r.0);
    let cancel = !loading(world);
    for (peer, seat) in seats.0 {
        let cancel_walk = cancel && seat.generation == generation;
        release(world, peer, seat, cancel_walk);
    }
}

/// Runs once per connected peer after host input and before the world pass.
/// Remove only the peer being processed so no other player's cursor, target,
/// held movement or group can be consumed by this input.
pub(super) fn drive_for(world: &mut World, peer: u64, input: Option<GuestInput>) -> GuestView {
    let mut previous = world
        .get_resource_mut::<Seats>()
        .and_then(|mut seats| seats.0.remove(&peer));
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
            release(world, peer, seat, cancel);
        }
        return waiting(if input.is_none() {
            "Disconnected"
        } else {
            "Waiting for the area"
        });
    }
    let input = input.unwrap_or_default();
    let w = rules::rules(world);
    let paused = orders_blocked(world);
    let area = selection::get_controlled_creature_area(w);
    let (selected, blocked_switch) = area.map_or_else(
        || (Vec::new(), None),
        |a| resolve_group(w, peer, a, previous.as_ref(), input, paused),
    );
    let next: Vec<_> = selected
        .into_iter()
        .filter_map(|id| Some((id, w.entity_of(id)?)))
        .collect();
    let changed = previous
        .as_ref()
        .is_some_and(|s| Some(s.area) != area || next.first() != Some(&(s.primary(), s.members[0].entity)));
    if changed && let Some(s) = previous.take() {
        release(world, peer, s, true);
    }
    let (Some(&(actor, _)), Some(area)) = (next.first(), area) else {
        return waiting("Waiting for a companion");
    };
    if paused && previous.is_none() {
        return waiting("Waiting for Player 1");
    }
    let mut seat = previous.unwrap_or_else(|| Seat {
        members: Vec::new(),
        area,
        generation,
        target: None,
        aim: None,
        wait_for_neutral: false,
        notice: None,
    });
    // Preserve the leader's target and cursor when only the rest of the selection changes.
    if seat
        .members
        .iter()
        .map(|m| (m.actor, m.entity))
        .ne(next.iter().copied())
    {
        let mut old = std::mem::take(&mut seat.members);
        for (id, entity) in next {
            let member = if let Some(i) = old.iter().position(|m| (m.actor, m.entity) == (id, entity)) {
                old.swap_remove(i)
            } else {
                claim(world, peer, id, entity)
            };
            seat.members.push(member);
        }
        for member in old {
            release_member(world, peer, member, true);
        }
    }
    let switching = input.cycle || input.companion.is_some() || input.action.changes_party();
    if !paused
        && !changed
        && !switching
        && input.action.caster == Some(actor)
        && let Some(request) = input.action.pause
        && request != rules::rules(world).paused()
    {
        rules::with_game(world, |f| {
            paragon_core::gui::tutorials::user_set_paused(&mut f.game, request)
        });
    }
    if paused {
        stop(world, &mut seat);
        seat.target = None;
        seat.aim = None;
        seat.notice = None;
    } else if switching {
        // Never apply an attack or skill from the same packet to the wrong companion.
        stop(world, &mut seat);
        seat.notice = blocked_switch.map(|reason| (reason, rules::rules(world).world_ms() + 1800));
    } else if !changed {
        update(world, peer, &mut seat, input);
    }
    let result = view(world, &seat);
    world.get_resource_or_init::<Seats>().0.insert(peer, seat);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use paragon_core::gui::quickbar;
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

    fn drive(world: &mut World, input: Option<GuestInput>) -> GuestView {
        drive_for(world, 1, input)
    }

    fn tick(w: &mut Rules) -> GuestView {
        drive(w.ecs_mut(), Some(GuestInput::default()))
    }

    fn select_group(w: &mut Rules, selection: Option<u8>) -> GuestView {
        drive(
            w.ecs_mut(),
            Some(GuestInput {
                action: Input {
                    selection,
                    toggle_all: selection.is_none(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        )
    }

    #[test]
    fn publication_reflects_a_later_players_pause_and_resume_for_every_guest() {
        let (mut w, _, _, _) = party();
        let join = Some(GuestInput::default());
        let mut first = drive_for(w.ecs_mut(), 10, join);
        assert!(!first.paused);
        w.set_paused(true, true);
        let second = drive_for(w.ecs_mut(), 20, join);
        refresh_pause(w.ecs(), &mut first);
        assert!(first.paused && first.tactical_pause);
        assert!(second.paused && second.tactical_pause);
        w.set_paused(false, true);
        refresh_pause(w.ecs(), &mut first);
        assert!(!first.paused && !first.tactical_pause);
        w.set_held(true);
        refresh_pause(w.ecs(), &mut first);
        assert!(first.paused && !first.tactical_pause);
    }

    #[test]
    fn guests_cannot_claim_each_others_companions_even_on_refresh_or_select_all() {
        let (mut w, hero, a, b) = party();
        let join = GuestInput::default();
        assert_eq!(drive_for(w.ecs_mut(), 10, Some(join)).selection, [a]);
        let resume = GuestInput {
            preferred: [Some(a), None, None, None],
            ..join
        };
        assert_eq!(drive_for(w.ecs_mut(), 20, Some(resume)).selection, [b]);
        assert!(drive_for(w.ecs_mut(), 30, Some(join)).actor.is_none());
        assert_eq!(owner(w.ecs(), a), Some(10));
        assert_eq!(owner(w.ecs(), b), Some(20));
        assert_eq!(owner(w.ecs(), hero), None);
        for request in [
            GuestInput { cycle: true, ..join },
            GuestInput {
                companion: Some(3),
                ..join
            },
            GuestInput {
                action: Input {
                    toggle_all: true,
                    ..Default::default()
                },
                ..join
            },
            GuestInput {
                action: Input {
                    selection: Some(0b111),
                    inclusive: true,
                    ..Default::default()
                },
                ..join
            },
        ] {
            assert_eq!(drive_for(w.ecs_mut(), 10, Some(request)).selection, [a]);
            assert_eq!(owner(w.ecs(), b), Some(20));
        }
        selection::set_selection_list(&mut w, &[hero, a], true);
        assert_eq!(owner(w.ecs(), a), None);
        assert!(drive_for(w.ecs_mut(), 10, Some(join)).actor.is_none());
        assert_eq!(drive_for(w.ecs_mut(), 20, Some(join)).selection, [b]);
        assert_eq!(w.party_state().selection.ids(), &[hero, a]);
    }

    #[test]
    fn talk_order_keeps_the_issuing_peer_when_the_companion_changes_hands() {
        use paragon_core::game::carry_out::GuestTalkOrder;
        let (mut w, hero, a, b) = party();
        let join = GuestInput::default();
        assert_eq!(drive_for(w.ecs_mut(), 10, Some(join)).actor, Some(a));
        assert_eq!(drive_for(w.ecs_mut(), 20, Some(join)).actor, Some(b));
        let area = w.place(b).unwrap().area;
        let target = w.add(ObjectType::Creature, "speaker", "", area, Position::ZERO);
        w.store_property(target, HEALTH, PropertyValue::Current, 15.);
        w.get_mut(target).unwrap().dialog.conversation = "greeting".into();
        let click = Input {
            caster: Some(b),
            interact: Some(target),
            ..Default::default()
        };
        group_action(&mut Game::bare(&mut w), 20, &[b], None, &mut None, click);
        let speaker = w.entity_of(b).unwrap();
        assert_eq!(w.ecs().get::<GuestTalkOrder>(speaker).unwrap().peer, Some(20));
        assert!(w.ecs().get::<GuestTalkOrder>(w.entity_of(hero).unwrap()).is_none());
        drive_for(w.ecs_mut(), 20, None);
        assert_eq!(drive_for(w.ecs_mut(), 30, Some(join)).actor, Some(b));
        assert_eq!(owner(w.ecs(), b), Some(30));
        assert_eq!(w.ecs().get::<GuestTalkOrder>(speaker).unwrap().peer, Some(20));
    }

    #[test]
    fn primary_clicks_reject_mixed_or_reassigned_groups_before_queuing_commands() {
        let (mut w, hero, a, b) = party();
        let join = Some(GuestInput::default());
        assert_eq!(drive_for(w.ecs_mut(), 10, join).actor, Some(a));
        assert_eq!(drive_for(w.ecs_mut(), 20, join).actor, Some(b));
        let area = w.place(a).unwrap().area;
        let npc = w.add(ObjectType::Creature, "speaker", "", area, Position::ZERO);
        w.store_property(npc, HEALTH, PropertyValue::Current, 15.);
        w.get_mut(npc).unwrap().dialog.conversation = "greeting".into();
        let click = |w: &mut Rules, group: &[u32]| {
            group_action(
                &mut Game::bare(w),
                10,
                group,
                None,
                &mut None,
                Input {
                    caster: Some(group[0]),
                    interact: Some(npc),
                    ..default()
                },
            );
        };
        for group in [&[a, b][..], &[a, hero], &[b], &[hero]] {
            click(&mut w, group);
        }
        drive_for(w.ecs_mut(), 10, None);
        assert_eq!(drive_for(w.ecs_mut(), 30, join).actor, Some(a));
        click(&mut w, &[a]);
        for member in [hero, a, b] {
            assert!(w.orders(member).unwrap().commands.is_empty());
        }
        assert_eq!(w.party_state().selection.ids(), &[hero]);
    }

    #[test]
    fn primary_and_direct_attacks_share_the_native_click_and_cannot_bypass_stealth() {
        let (mut w, hero, a, b) = party();
        let join = Some(GuestInput::default());
        assert_eq!(drive_for(w.ecs_mut(), 10, join).actor, Some(a));
        assert_eq!(drive_for(w.ecs_mut(), 20, join).actor, Some(b));
        let area = w.place(a).unwrap().area;
        let foe = w.add(ObjectType::Creature, "enemy", "", area, Position::ZERO);
        w.store_property(foe, HEALTH, PropertyValue::Current, 15.);
        w.set_group_hostility(0, 1, 1);
        w.set_group_id(foe, 1);
        let click = |w: &mut Rules| {
            let mut game = Game::bare(w);
            explore_actions::perform_primary_action(&mut game, foe);
            for (peer, actor, direct) in [(10, a, true), (20, b, false)] {
                group_action(
                    &mut game,
                    peer,
                    &[actor],
                    None,
                    &mut None,
                    Input {
                        caster: Some(actor),
                        attack: direct,
                        attack_target: direct.then_some(foe),
                        interact: (!direct).then_some(foe),
                        ..default()
                    },
                );
            }
        };
        w.creature_mut(foe).unwrap().concealment.stealth_mode = 1;
        click(&mut w);
        for member in [hero, a, b] {
            assert!(w.orders(member).unwrap().commands.is_empty());
            assert_eq!(w.creature(member).unwrap().combat.attack_target(), None);
        }
        w.creature_mut(foe).unwrap().concealment.stealth_mode = 0;
        click(&mut w);
        for member in [hero, a, b] {
            let commands = &w.orders(member).unwrap().commands;
            assert_eq!(commands.len(), 1);
            assert_eq!(commands[0].kind, paragon_core::game::commands::ATTACK);
            assert_eq!(commands[0].objects, [foe]);
            assert!(commands[0].player_issued);
            assert_eq!(w.creature(member).unwrap().combat.attack_target(), Some(foe));
        }
        assert_eq!(w.party_state().selection.ids(), &[hero]);
    }

    #[test]
    fn disconnect_releases_only_that_guests_walk_and_lod_origin() {
        let (mut w, _, a, b) = party();
        w.place_mut(b).unwrap().position = Position::new(50., 1., 3.);
        let walk = GuestInput {
            direction: Vec2::X,
            ..Default::default()
        };
        assert_eq!(drive_for(w.ecs_mut(), 10, Some(walk)).actor, Some(a));
        assert_eq!(drive_for(w.ecs_mut(), 20, Some(walk)).actor, Some(b));
        assert!(steering(w.ecs(), a) && steering(w.ecs(), b));
        assert_eq!(
            guest_foci(&w),
            [w.place(a).unwrap().position, w.place(b).unwrap().position]
        );
        drive_for(w.ecs_mut(), 10, None);
        assert_eq!(owner(w.ecs(), a), None);
        assert_eq!(owner(w.ecs(), b), Some(20));
        assert!(moves(&w, a).next().is_none() && moves(&w, b).next().is_some());
        assert_eq!(guest_foci(&w), [w.place(b).unwrap().position]);
        assert_eq!(drive_for(w.ecs_mut(), 30, Some(walk)).actor, Some(a));
        assert_eq!(owner(w.ecs(), a), Some(30));
        release_all(w.ecs_mut());
        assert!(guest_foci(&w).is_empty());
        for id in [a, b] {
            assert!(moves(&w, id).next().is_none());
            assert!(owner(w.ecs(), id).is_none());
            assert!(!GuestControlled::owns(&w, id));
        }
    }

    #[test]
    fn guest_box_and_select_all_preserve_primary_and_respect_host_priority() {
        let (mut w, hero, a, b) = party();
        assert_eq!(select_group(&mut w, Some(0b100)).selection, [b]);
        assert_eq!(select_group(&mut w, Some(0b1111)).selection, [b, a]);
        assert_eq!(select_group(&mut w, Some(1)).selection, [b, a]);
        assert_eq!(w.party_state().selection.ids(), &[hero]);
        assert!(GuestControlled::owns(&w, a) && GuestControlled::owns(&w, b));
        assert_eq!(select_group(&mut w, None).selection, [b]);
        assert!(!GuestControlled::owns(&w, a));
        assert_eq!(select_group(&mut w, None).selection, [b, a]);
        selection::set_selection(&mut w, b, false);
        assert_eq!(tick(&mut w).selection, [a]);
        assert!(!GuestControlled::owns(&w, b));
        assert_eq!(w.party_state().selection.ids(), &[b]);
        assert_eq!(select_group(&mut w, None).selection, [a, hero]);
        w.store_property(a, HEALTH, PropertyValue::Current, 0.0);
        assert_eq!(tick(&mut w).selection, [hero]);
        assert!(!GuestControlled::owns(&w, a));
    }

    #[test]
    fn consecutive_shift_clicks_use_current_members_and_keep_at_least_one() {
        let (mut w, hero, a, b) = party();
        let shift = |w: &mut Rules, slot| {
            drive(
                w.ecs_mut(),
                Some(GuestInput {
                    companion: Some(slot),
                    action: Input {
                        companion: Some(slot),
                        inclusive: true,
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            )
            .selection
        };
        assert_eq!(tick(&mut w).selection, [a]);
        assert_eq!(shift(&mut w, 2), [a]);
        assert_eq!(shift(&mut w, 3), [a, b]);
        assert_eq!(shift(&mut w, 2), [b]);
        assert_eq!(shift(&mut w, 1), [b]);
        let add_box = GuestInput {
            action: Input {
                selection: Some(0b011),
                inclusive: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(drive(w.ecs_mut(), Some(add_box)).selection, [b, a]);
        assert_eq!(w.party_state().selection.ids(), &[hero]);
    }

    #[test]
    fn group_steering_stops_each_walk_on_removal_and_disconnect() {
        let (mut w, hero, a, b) = party();
        assert_eq!(select_group(&mut w, Some(0b110)).selection, [a, b]);
        let movement = GuestInput {
            direction: Vec2::X,
            ..Default::default()
        };
        drive(w.ecs_mut(), Some(movement));
        for id in [a, b] {
            assert!(steering(w.ecs(), id));
            let walk = moves(&w, id).next().unwrap();
            assert!(walk.player_issued);
            assert_eq!(walk.vectors[0], Position::new(3.5, 2., 3.));
        }
        assert!(moves(&w, hero).next().is_none());
        selection::set_selection_list(&mut w, &[hero, b], true);
        assert_eq!(drive(w.ecs_mut(), Some(movement)).selection, [a]);
        assert!(moves(&w, b).next().is_none());
        assert!(!steering(w.ecs(), b));
        assert!(moves(&w, a).next().is_some());
        drive(w.ecs_mut(), None);
        for id in [a, b] {
            assert!(!GuestControlled::owns(&w, id));
            assert!(moves(&w, id).next().is_none());
        }
        assert_eq!(w.party_state().selection.ids(), &[hero, b]);
    }

    #[test]
    fn group_is_restored_after_checkpoint_and_can_change_during_tactical_pause() {
        let (mut w, hero, a, b) = party();
        let resume = GuestInput {
            preferred: [Some(b), Some(a), None, None],
            ..Default::default()
        };
        assert_eq!(drive(w.ecs_mut(), Some(resume)).selection, [b, a]);
        w.set_paused(true, false);
        assert_eq!(select_group(&mut w, Some(2)).selection, [b, a]);
        w.set_paused(false, true);
        w.set_paused(true, true);
        assert_eq!(select_group(&mut w, Some(2)).selection, [a]);
        assert_eq!(select_group(&mut w, Some(6)).selection, [a, b]);
        assert_eq!(w.party_state().selection.ids(), &[hero]);
        drive(w.ecs_mut(), None);
        assert!(!GuestControlled::owns(&w, a) && !GuestControlled::owns(&w, b));
    }

    #[test]
    fn group_orders_use_native_formation_and_attack_only_with_the_current_primary() {
        let (mut w, hero, a, b) = party();
        let area = w.place(a).unwrap().area;
        let foe = w.add(ObjectType::Creature, "enemy", "", area, Position::new(5., 2., 3.));
        w.store_property(foe, HEALTH, PropertyValue::Current, 15.);
        w.set_group_hostility(0, 1, 1);
        w.set_group_id(foe, 1);
        let selected = select_group(&mut w, Some(0b111)).selection;
        let at = Position::new(9., 7., 3.);
        rules::with_tables(w.ecs_mut(), |game| {
            let group = selection::OrderGroup::for_peer(game.world, 1, &selected).unwrap();
            follow::move_click_for(game, at, &group);
        });
        assert_eq!(moves(&w, a).next().unwrap().vectors[0], at);
        assert_ne!(moves(&w, b).next().unwrap().vectors[0], at);
        assert!(moves(&w, hero).next().is_none());
        let attack = |w: &mut Rules, caster| {
            rules::with_tables(w.ecs_mut(), |game| {
                group_action(
                    game,
                    1,
                    &selected,
                    None,
                    &mut None,
                    Input {
                        caster: Some(caster),
                        attack: true,
                        attack_target: Some(foe),
                        ..Default::default()
                    },
                );
            });
        };
        attack(&mut w, b);
        assert_eq!(w.creature(a).unwrap().combat.attack_target(), None);
        attack(&mut w, a);
        for member in [a, b] {
            assert_eq!(w.creature(member).unwrap().combat.attack_target(), Some(foe));
        }
        assert!(w.orders(hero).unwrap().commands.is_empty());
        assert_eq!(w.party_state().selection.ids(), &[hero]);
    }

    #[test]
    fn guest_cycles_and_yields_to_host_without_changing_party_or_selection() {
        let (mut w, hero, a, b) = party();
        let first = tick(&mut w);
        assert_eq!(first.actor, Some(a));
        assert_eq!(first.position, Vec3::new(1.0, 3.0, -2.0));
        assert_eq!(first.hp, 15.0);
        assert!(GuestControlled::owns(&w, a));
        assert_eq!(guest_foci(&w), [w.place(a).unwrap().position]);
        let cycle = GuestInput {
            cycle: true,
            ..Default::default()
        };
        assert_eq!(drive(w.ecs_mut(), Some(cycle)).actor, Some(b));
        assert!(!GuestControlled::owns(&w, a));
        assert!(GuestControlled::owns(&w, b));
        assert_eq!(w.party_state().selection.ids(), &[hero]);
        selection::set_selection(&mut w, b, false);
        assert_eq!(tick(&mut w).actor, Some(hero));
        assert!(GuestControlled::owns(&w, hero));
        assert_eq!(w.party_state().selection.ids(), &[b]);
        selection::set_selection_list(&mut w, &[b, a], true);
        assert_eq!(tick(&mut w).actor, Some(hero));
        selection::set_selection_list(&mut w, &[b, a, hero], true);
        assert!(tick(&mut w).actor.is_none());
        assert!(guest_foci(&w).is_empty());
        assert_eq!(w.party_state().selection.ids(), &[b, a, hero]);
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
        assert_eq!(press(&mut w, 1).status, "Selected by Player 1");
        assert_eq!(press(&mut w, 4).status, "Party slot is empty");
        assert_eq!(tick(&mut w).actor, Some(b));
        assert_eq!(w.party_state().selection.ids(), &[hero]);
        selection::set_selection(&mut w, a, false);
        assert_eq!(press(&mut w, 2).status, "Selected by Player 1");
        let cycle = GuestInput {
            cycle: true,
            ..Default::default()
        };
        assert_eq!(drive(w.ecs_mut(), Some(cycle)).actor, Some(hero));
        assert_eq!(w.party_state().selection.ids(), &[a]);
        assert_eq!(press(&mut w, 3).actor, Some(b));
        selection::set_selection(&mut w, hero, false);
        w.set_paused(true, false);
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
            preferred: [Some(second), None, None, None],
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
            action: Input {
                attack: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(tick(&mut w).actor, Some(a));
        w.game_mode_controller_mut().set_mode_for_test(GameMode::Dialog);
        let paused = drive(w.ecs_mut(), Some(input));
        assert_eq!(paused.actor, Some(a));
        assert!(guest_foci(&w).is_empty());
        assert!(paused.paused);
        assert!(w.orders(a).unwrap().commands.is_empty());
        w.game_mode_controller_mut().set_mode_for_test(GameMode::Explore);
        w.set_paused(true, false);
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
        w.ecs_mut().resource_mut::<Seats>().0.get_mut(&1).unwrap().target = Some(enemy);
        w.set_paused(true, false);
        assert!(tick(&mut w).target.is_none());
        w.set_paused(false, true);
        w.ecs_mut().resource_mut::<Seats>().0.get_mut(&1).unwrap().target = Some(enemy);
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
            let mut pending = None;
            let input = Input {
                caster: Some(actor),
                ability: true,
                slot: Some(id),
                force_self: id == 2,
                ..default()
            };
            assert_eq!(act(&mut game, actor, None, &mut pending, input), "");
            assert!(pending.is_none());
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
        assert_eq!(tick(w).actor, Some(actor));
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
        let (mut w, hero, actor, _) = party();
        let mut game = ability_game(&mut w, actor);
        game.world.interface_mut().quickbars.remove(&actor);
        let mut pending = None;
        let book = |id| Input {
            caster: Some(actor),
            ability: true,
            talent: Some(id),
            ..default()
        };
        for id in [0, paragon_coop::MAX_TALENT_ID + 1, 6, 8, 9, 10] {
            assert_ne!(act(&mut game, actor, None, &mut pending, book(id)), "");
            assert!(pending.is_none());
        }
        assert!(game.world.abilities_mut(actor).unwrap().cooldowns_mut().set(7, "", 3.0));
        assert_eq!(
            act(&mut game, actor, None, &mut pending, book(7)),
            "Ability on cooldown"
        );
        assert!(game.world.orders(actor).unwrap().commands.is_empty());
        assert_eq!(act(&mut game, actor, None, &mut pending, book(1)), "");
        let order = game.world.orders(actor).unwrap().commands.front().unwrap();
        assert_eq!(order.ints, [1]);
        assert_eq!(order.objects, [actor, OBJECT_INVALID]);
        assert!(game.world.orders(hero).unwrap().commands.is_empty());
    }

    #[test]
    fn native_targeting_waits_for_the_chosen_ally_and_never_takes_over_player_one() {
        let (mut w, hero, actor, other) = party();
        let mut game = ability_game(&mut w, actor);
        let mut aim = None;
        let click = |slot| Input {
            caster: Some(actor),
            ability: true,
            slot: Some(slot),
            ..default()
        };
        let pick = |generation, pick| Input {
            caster: Some(actor),
            pick: Some((generation, pick)),
            ..default()
        };
        let primary = begin_aim(&mut game, hero, 3, OBJECT_INVALID, ability::TARGET_HOSTILE).unwrap();
        let mut cursor = CursorTarget::default();
        cursor.begin_targeting(
            game.world.interface_mut(),
            &|_, _, _| None,
            primary.ability,
            hero,
            OBJECT_INVALID,
            primary.target_type,
        );
        game.world.input_mut().aim = cursor;
        // A spell that also permits self must wait for a click. A hostile-only
        // spell must start the cursor even in an empty room.
        for slot in [2, 3, 4, 5] {
            assert_eq!(act(&mut game, actor, None, &mut aim, click(slot)), "");
            assert_eq!(aim.as_ref().unwrap().ability, i32::from(slot));
            assert!(game.world.orders(actor).unwrap().commands.is_empty());
        }
        let stale = aim.as_ref().unwrap().generation;
        act(&mut game, actor, None, &mut aim, click(4));
        let current = aim.as_ref().unwrap().generation;
        act(&mut game, actor, None, &mut aim, pick(stale, AimPick::Object(hero)));
        act(&mut game, actor, None, &mut aim, pick(current, AimPick::Object(actor)));
        act(
            &mut game,
            actor,
            None,
            &mut aim,
            pick(current, AimPick::Point([0., 0., 0.])),
        );
        act(&mut game, other, None, &mut aim, pick(current, AimPick::Object(hero)));
        assert!(game.world.orders(actor).unwrap().commands.is_empty());
        assert!(aim.is_some());
        game.world.set_paused(true, true);
        act(&mut game, actor, None, &mut aim, pick(current, AimPick::Object(hero)));
        assert!(aim.is_none());
        assert!(game.world.paused());
        let order = game.world.orders(actor).unwrap().commands.front().unwrap();
        assert_eq!(order.objects, [hero, OBJECT_INVALID]);
        assert_eq!(order.ints, [4]);
        assert_eq!(game.world.input().aim.aim().unwrap().caster, hero);
        assert!(game.world.orders(hero).unwrap().commands.is_empty());
        assert_eq!(game.world.party_state().selection.ids(), &[hero]);
    }

    #[test]
    fn cancel_does_not_cast_and_never_falls_back_to_an_enemy() {
        let (mut w, _, actor, enemy) = party();
        let mut game = ability_game(&mut w, actor);
        let mut aim = None;
        let click = Input {
            caster: Some(actor),
            ability: true,
            slot: Some(3),
            ..default()
        };
        game.world.creature_mut(enemy).unwrap().hostility.is_hostile = true;
        act(&mut game, actor, None, &mut aim, click);
        let generation = aim.as_ref().unwrap().generation;
        act(
            &mut game,
            actor,
            None,
            &mut aim,
            Input {
                caster: Some(actor),
                pick: Some((generation, AimPick::Cancel)),
                ..default()
            },
        );
        assert!(aim.is_none());
        assert!(game.world.orders(actor).unwrap().commands.is_empty());
        let area = game.world.place(actor).unwrap().area;
        let foe = game
            .world
            .add(ObjectType::Creature, "foe", "", area, Position::new(1., 2., 3.));
        game.world.store_property(foe, HEALTH, PropertyValue::Current, 15.);
        game.world.creature_mut(foe).unwrap().hostility.is_hostile = true;
        act(&mut game, actor, Some(foe), &mut aim, click);
        assert!(aim.is_none());
        assert_eq!(
            game.world.orders(actor).unwrap().commands.front().unwrap().objects[0],
            foe
        );
    }

    #[test]
    fn guest_ability_checks_slot_and_uses_native_cooldowns() {
        let (mut w, _, actor, _) = party();
        let mut game = ability_game(&mut w, actor);
        let slot = |s| Input {
            caster: Some(actor),
            ability: true,
            slot: Some(s),
            ..default()
        };
        let mut aim = None;
        for s in [0, 6, 8, 9, 10, 51] {
            assert_ne!(act(&mut game, actor, None, &mut aim, slot(s)), "");
            assert!(aim.is_none());
        }
        assert!(game.world.abilities_mut(actor).unwrap().cooldowns_mut().set(1, "", 3.));
        assert_eq!(act(&mut game, actor, None, &mut aim, slot(1)), "Ability on cooldown");
        let bar = game.world.interface_mut().quickbars.get_mut(&actor).unwrap();
        bar.slots.get_mut(&(bar.current, 0)).unwrap().tag = "gone".into();
        assert_eq!(act(&mut game, actor, None, &mut aim, slot(1)), "Item unavailable");
        assert!(game.world.orders(actor).unwrap().commands.is_empty());
        combat::modal::set_modal_ability(&mut game, actor, 7, true, true);
        assert!(game.world.creature(actor).unwrap().modal.contains(&7));
        // Turning a mode off sends COMMAND_PENDING. The content script that
        // clears the mode is absent in Game::bare. No new cast should start.
        assert_eq!(act(&mut game, actor, None, &mut aim, slot(7)), "");
        assert!(aim.is_none());
        assert!(game.world.orders(actor).unwrap().commands.is_empty());
    }

    #[test]
    fn attack_targets_only_a_living_perceived_enemy_in_reach_and_leaves_host_orders_alone() {
        let (mut w, hero, actor, friend) = party();
        let area = w.place(actor).unwrap().area;
        w.set_group_hostility(0, 1, 1);
        let [near, far, outside] = [3.0, 7.0, 30.0].map(|x| {
            let id = w.add(ObjectType::Creature, "enemy", "", area, Position::new(x, 2.0, 3.0));
            w.store_property(id, HEALTH, PropertyValue::Current, 15.0);
            w.set_group_id(id, 1);
            id
        });
        assert_eq!(refresh_target(&w, actor, None, true), None);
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
        rules::with_tables(w.ecs_mut(), |game| {
            act(
                game,
                actor,
                None,
                &mut None,
                Input {
                    caster: Some(actor),
                    attack: true,
                    attack_target: Some(far),
                    ..default()
                },
            );
        });
        assert_eq!(w.creature(actor).unwrap().combat.attack_target(), Some(far));
        let order = w.orders(actor).unwrap().commands.front().unwrap();
        assert_eq!(order.kind, paragon_core::game::commands::ATTACK);
        assert_eq!(order.objects, [far]);
        assert!(order.player_issued);
        assert!(w.orders(hero).unwrap().commands.is_empty());
        assert_eq!(w.party_state().selection.ids(), &[hero]);
    }
}
