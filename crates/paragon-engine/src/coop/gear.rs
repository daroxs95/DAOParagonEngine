//! The local movies only describe the edit. The host resolves the assigned character
//! and item from its own roster and inventory, then calls the native GUI handlers.
use crate::ui::gui::screen_messages::inventory::{self, ItemAction};
use crate::{scripting::rules, ui::gui::SharedTree};
use bevy::prelude::*;
use paragon_coop::{EquipmentResult, GearAction};
use paragon_core::game::items::GuiItemMove;
use paragon_core::{
    game::{
        Game,
        combat::ability,
        effects::{FLAG_DISABLE_INPUT, queries::effects_flags},
        items,
        party::{GuestControlled, selection},
    },
    gui::{panels::messages::parse_set_quickslot_args, quickbar},
    tables::{abi_base, bitm_base},
    world::World as Rules,
};
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
    time::{Duration, Instant},
};

#[derive(Resource, Default)]
struct Pending {
    edits: VecDeque<(Instant, u32, GearAction)>,
    sent: Option<Instant>,
    sequence: u32,
    waiting: Option<(u32, Instant)>,
    notice: Option<(Instant, &'static str)>,
}

impl Pending {
    fn notice(&mut self, text: &'static str) {
        self.notice = Some((Instant::now(), text));
    }

    fn receive(&mut self, receipt: Option<(u32, EquipmentResult)>) -> Option<GuiItemMove> {
        let (seq, sent) = self.waiting?;
        if let Some((id, outcome)) = receipt.filter(|(id, _)| *id == seq) {
            self.waiting = None;
            let moved = GuiItemMove {
                done: outcome.done,
                sound_row: outcome.sound_row.map(i32::from),
                flash_full: outcome.flash_full,
            };
            self.notice(if moved.done {
                "Equipment changed"
            } else if moved.flash_full {
                "Inventory full. Item still equipped."
            } else {
                "Equipment unchanged"
            });
            if std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("gear") {
                eprintln!("NATIVE gear receipt {id} {moved:?}");
            }
            return Some(moved);
        }
        if sent.elapsed() >= Duration::from_secs(3) {
            self.waiting = None;
            self.notice("Equipment change unconfirmed");
        }
        None
    }
}

pub(super) fn feedback(world: &World) -> Option<&'static str> {
    let pending = world.get_resource::<Pending>()?;
    if pending.waiting.is_some() {
        return Some("Changing equipment…");
    }
    let (at, text) = pending.notice?;
    (at.elapsed() < Duration::from_secs(4)).then_some(text)
}

pub(super) fn request(
    world: &mut World,
    actor: Option<u32>,
    state: &paragon_coop::Snapshot,
) -> Option<paragon_coop::Input> {
    let mut pending = world.get_resource_mut::<Pending>()?;
    let moved = pending.receive(state.equipment);
    if pending.waiting.is_some() {
        return None;
    }
    if actor.is_none() && !pending.edits.is_empty() {
        pending.edits.clear();
        pending.notice("Wait for play to resume and try again");
    }
    if let Some(moved) = moved
        && let Some(tree) = world.get_resource::<SharedTree>()
    {
        inventory::present(tree, moved);
    }
    let action = take(world, actor)?;
    let mut input = paragon_coop::Input {
        gear: Some(action),
        caster: state.actor,
        ..default()
    };
    if matches!(action, GearAction::Equip { .. } | GearAction::Unequip { .. }) {
        let mut pending = world.resource_mut::<Pending>();
        pending.sequence = pending.sequence.wrapping_add(1).max(1);
        input.seq = pending.sequence;
        pending.waiting = Some((input.seq, Instant::now()));
    }
    Some(input)
}

pub(super) fn clear(world: &mut World) {
    world.remove_resource::<Pending>();
}

pub(super) fn enqueue(w: &mut Rules, actor: u32, action: GearAction) {
    if selection::controlled(w.party_state()) != actor {
        return;
    }
    let mut pending = w.ecs_mut().get_resource_or_init::<Pending>();
    if pending.edits.len() < 8 {
        pending.edits.push_back((Instant::now(), actor, action));
    }
}

/// One drag can write two slots. Keep both writes over separate network ticks.
pub(super) fn take(world: &mut World, actor: Option<u32>) -> Option<GearAction> {
    let mut pending = world.get_resource_mut::<Pending>()?;
    pending
        .edits
        .retain(|(at, id, _)| Some(*id) == actor && at.elapsed() < Duration::from_secs(2));
    if pending
        .sent
        .is_some_and(|sent| sent.elapsed() < Duration::from_millis(80))
    {
        return None;
    }
    let (_, _, action) = pending.edits.pop_front()?;
    pending.sent = Some(Instant::now());
    Some(action)
}

// Object IDs may differ between the two loads. Compare item data from the save
// before using an ID. The marker is a consistency check, never authorization.
fn marker(w: &Rules, id: u32) -> Option<u64> {
    let obj = w.get(id)?;
    let data = w.item(id)?;
    let mut h = DefaultHasher::new();
    (
        &obj.tag,
        &obj.resref,
        data.base_item,
        data.variation,
        data.material,
        data.ability,
        data.value,
    )
        .hash(&mut h);
    (&data.props.properties, &data.props.powers).hash(&mut h);
    for &rune in &data.runes {
        w.get(rune).map(|r| (&r.tag, &r.resref)).hash(&mut h);
    }
    Some(h.finish().max(1))
}

fn resolve(w: &Rules, actor: u32, id: u32, expected: u64, worn: bool) -> Option<u32> {
    let owner = if worn { actor } else { w.party() };
    let candidates = if worn {
        w.holdings(actor)?.equipped.values().copied().collect::<Vec<_>>()
    } else {
        w.party_backpack()
    };
    let mut matches = candidates.into_iter().filter(|&item| {
        w.item(item)
            .is_some_and(|i| i.owner == owner && !i.made && !i.plot && (!worn || !i.irremovable))
            && marker(w, item) == Some(expected)
    });
    let first = matches.next()?;
    if first == id {
        return Some(id);
    }
    let mut unique = true;
    for item in matches {
        if item == id {
            return Some(id);
        }
        unique = false;
    }
    // Never let a repeat of an edit pick another copy of an item that has
    // already moved between the party inventory and an equipment slot.
    (unique && marker(w, id) != Some(expected)).then_some(first)
}

fn parse(w: &Rules, actor: u32, name: &str, args: &str) -> Option<GearAction> {
    match name {
        "SelectedChar.SwitchWeaponSet" | "SelectedChar.SwitchWeaponSetNow" => Some(GearAction::SwapWeapons),
        "SelectedChar.SetQuickslot" => {
            let (who, slot, ability, tag, _) = parse_set_quickslot_args(args)?;
            if who != actor
                || !(0..quickbar::QUICKSLOTS).contains(&slot)
                || !(0..=paragon_coop::MAX_TALENT_ID).contains(&ability)
            {
                return None;
            }
            let item = if ability != 0 && !tag.is_empty() {
                let id = ability::find_ability_item(w, actor, ability, tag, true)?;
                Some((id, marker(w, id)?))
            } else {
                None
            };
            Some(GearAction::Quickslot {
                slot: slot as u8,
                ability,
                item,
            })
        }
        _ => None,
    }
}

pub(super) fn consume(w: &mut Rules, tree: &SharedTree, name: &str, args: &str) -> bool {
    if !matches!(
        name,
        "SelectedChar.SwitchWeaponSet" | "SelectedChar.SwitchWeaponSetNow" | "SelectedChar.SetQuickslot"
    ) {
        return false;
    }
    let actor = selection::controlled(w.party_state());
    if tree.lock().selected_char.is_none_or(|selected| selected == actor)
        && let Some(action) = parse(w, actor, name, args)
    {
        enqueue(w, actor, action);
    }
    true
}

// The standard inventory handler has already resolved the selected character,
// item and slot. The network carries just the intent and an item identity check.
fn item_request(w: &Rules, item: u32, action: ItemAction) -> Option<GearAction> {
    let marker = marker(w, item)?;
    match action {
        ItemAction::Equip(slot) if slot == 255 || (0..20).contains(&slot) => Some(GearAction::Equip {
            item,
            marker,
            slot: slot as u8,
        }),
        ItemAction::Unequip => Some(GearAction::Unequip { item, marker }),
        _ => None,
    }
}

pub(crate) fn queue_item(w: &mut Rules, actor: u32, item: u32, action: ItemAction) {
    if actor != selection::controlled(w.party_state()) {
        w.ecs_mut()
            .get_resource_or_init::<Pending>()
            .notice("Select this character before changing equipment");
    } else if let Some(action) = item_request(w, item, action) {
        enqueue(w, actor, action);
    } else {
        w.ecs_mut()
            .get_resource_or_init::<Pending>()
            .notice("Equipment unchanged");
    }
}

/// Validate the sender's access before giving a move to the same native handler
/// as a local click. The game decides capacity, stack merging, sounds and feedback.
fn equipment(game: &mut Game<'_>, actor: u32, action: GearAction) -> Option<GuiItemMove> {
    let w = &*game.world;
    if !w.creature(actor)?.gear.can_change_equipment || effects_flags(w, game.tables, actor) & FLAG_DISABLE_INPUT != 0 {
        return None;
    }
    let (item, command) = match action {
        GearAction::Unequip { item, marker } => (resolve(w, actor, item, marker, true)?, ItemAction::Unequip),
        GearAction::Equip { item, marker, slot } => {
            let item = resolve(w, actor, item, marker, false)?;
            // Native equip can remove ammunition before rejecting an invalid slot.
            let mask = bitm_base::equippable_slots(game.tables, w.item(item)?.base_item)
                & items::can_use::available_slots(game.tables, &w.get(actor)?.tag);
            if mask == 0 || (slot != u8::MAX && (slot >= 20 || mask & (1 << slot) == 0)) {
                return None;
            }
            (item, ItemAction::Equip(i32::from(slot)))
        }
        _ => return None,
    };
    Some(command.apply(game, actor, item))
}

fn change(game: &mut Game<'_>, actor: u32, action: GearAction) -> bool {
    let w = &*game.world;
    let Some(c) = w.creature(actor) else {
        return false;
    };
    if effects_flags(w, game.tables, actor) & FLAG_DISABLE_INPUT != 0 {
        return false;
    }
    match action {
        GearAction::SwapWeapons => {
            let Some(obj) = w.get(actor) else {
                return false;
            };
            if !c.gear.can_change_equipment
                || !items::can_use::equipment_layout(game.tables, &obj.tag).can_switch_weapon_sets
            {
                return false;
            }
            let old = c.gear.active_weapon_set;
            quickbar::handle_message_switch_weapon_set_message(game, actor);
            game.world
                .creature(actor)
                .is_some_and(|c| c.gear.active_weapon_set != old)
        }
        GearAction::Quickslot { slot, ability, item } => {
            let Some(bar) = w.interface().quickbars.get(&actor) else {
                return false;
            };
            let key = (bar.current, i32::from(slot));
            if bar.locked || key.1 >= quickbar::QUICKSLOTS || !(0..=paragon_coop::MAX_TALENT_ID).contains(&ability) {
                return false;
            }
            let (tag, template) = if let Some((id, expected)) = item {
                let Some(id) = resolve(w, actor, id, expected, false) else {
                    return false;
                };
                let Some(obj) = w.get(id) else {
                    return false;
                };
                if ability == 0
                    || obj.tag.is_empty()
                    || ability::find_ability_item(w, actor, ability, &obj.tag, true) != Some(id)
                {
                    return false;
                }
                (obj.tag.clone(), obj.resref.clone())
            } else {
                if ability != 0
                    && (!w.abilities(actor).is_some_and(|a| a.holds(ability))
                        || !matches!(abi_base::ability_type(game.tables, ability), Some(1..=3)))
                {
                    return false;
                }
                (String::new(), String::new())
            };
            let previous = bar.slots.get(&key).cloned();
            quickbar::game_mode_explore_handle_message_set_quickslot_message(
                game, actor, key.1, ability, &tag, &template,
            );
            game.world
                .interface()
                .quickbars
                .get(&actor)
                .is_some_and(|bar| bar.slots.get(&key) != previous.as_ref())
        }
        _ => false,
    }
}

pub(super) fn apply(world: &mut World, actor: u32, action: GearAction) -> GuiItemMove {
    if !rules::has_rules(world) || !GuestControlled::owns(rules::rules(world), actor) {
        return default();
    }
    let done = match action {
        GearAction::Equip { .. } | GearAction::Unequip { .. } => {
            return rules::with_game(world, |f| equipment(&mut f.game, actor, action))
                .flatten()
                .unwrap_or_default();
        }
        GearAction::LevelUp { .. } | GearAction::AutoLevelUp | GearAction::SetAutoLevel { .. } => {
            super::leveling::apply(world, actor, action)
        }
        _ => rules::with_game(world, |f| change(&mut f.game, actor, action)).unwrap_or(false),
    };
    GuiItemMove { done, ..default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paragon_core::{
        math::Vec3 as Position,
        world::{game::Data, state::object::ObjectType},
    };

    struct Tables;
    impl Data for Tables {
        fn m2da_int(&self, table: i32, column: &str, _: i32, _: &str) -> Option<i32> {
            match (table, column) {
                (6, "EquippableSlots") => Some(1 << items::SLOT_CHEST),
                (1, "AbilityType") => Some(2),
                (1, "UseType") => Some(1),
                _ => None,
            }
        }
    }

    fn pack(w: &mut Rules) -> u32 {
        let id = w.add(ObjectType::Item, "armor", "coat", w.module(), Position::ZERO);
        let mut data = items::ItemData::of(&items::ItemTemplate {
            base_item: 321,
            ..default()
        });
        let party = w.party();
        data.owner = party;
        let entity = w.entity_of(id).unwrap();
        w.ecs_mut().entity_mut(entity).insert(data);
        w.holdings_mut(party).unwrap().inventory.push(id);
        id
    }

    #[test]
    fn inventory_checks_item_identity_and_wearer_before_native_moves() {
        let mut w = Rules::default();
        paragon_core::game::party::membership::join_new_game(&mut w);
        let actor = w.hero();
        w.creature_mut(actor).unwrap().gear.can_change_equipment = true;
        let item = pack(&mut w);
        let expected = marker(&w, item).unwrap();
        assert_eq!(resolve(&w, actor, item, expected + 1, false), None);
        assert_eq!(resolve(&w, actor, 9999, expected, false), Some(item));
        let second = pack(&mut w);
        assert_eq!(resolve(&w, actor, 9999, expected, false), None);
        let action = item_request(&w, item, ItemAction::Equip(4)).unwrap();
        let invalid = item_request(&w, item, ItemAction::Equip(2)).unwrap();
        let mut game = Game::bare(&mut w);
        game.tables = &Tables;
        assert!(equipment(&mut game, actor, invalid).is_none());
        assert!(game.world.party_backpack().contains(&item));
        assert!(equipment(&mut game, actor, action).unwrap().done);
        assert_eq!(game.world.holdings(actor).unwrap().equipped.get(&4), Some(&item));
        let other = game.world.add(ObjectType::Creature, "other", "", actor, Position::ZERO);
        assert_eq!(resolve(game.world, other, item, expected, true), None);
        assert_eq!(resolve(game.world, actor, second, expected, true), None);
        assert!(equipment(&mut game, actor, action).is_none());
        let remove = item_request(game.world, item, ItemAction::Unequip).unwrap();
        let party = game.world.party();
        game.world.set_max_slots(party, 1);
        assert!(equipment(&mut game, actor, remove).unwrap().flash_full);
        assert_eq!(game.world.holdings(actor).unwrap().equipped.get(&4), Some(&item));
        assert!(!game.world.party_backpack().contains(&item));
        game.world.set_max_slots(party, 2);
        assert!(equipment(&mut game, actor, remove).unwrap().done);
        assert!(!game.world.holdings(actor).unwrap().equipped.contains_key(&4));
        assert!(game.world.party_backpack().contains(&item));
        assert!(equipment(&mut game, actor, remove).is_none());
    }

    #[test]
    fn quickbar_edits_require_ownership_and_valid_learned_abilities() {
        use paragon_core::game::abilities::giving::{Acquisition, add_ability};
        let mut w = Rules::default();
        let actor = w.hero();
        let mut game = Game::bare(&mut w);
        game.tables = &Tables;
        assert!(add_ability(&mut game, actor, 5, None, Acquisition::FromSave));
        game.world.interface_mut().quickbars.entry(actor).or_default();
        let action = parse(game.world, actor, "SelectedChar.SetQuickslot", &format!("{actor} 49 5")).unwrap();
        assert!(parse(game.world, actor, "SelectedChar.SetQuickslot", &format!("{actor} 50 5")).is_none());
        assert!(parse(game.world, actor, "SelectedChar.SetQuickslot", "9999 1 5").is_none());
        assert!(change(&mut game, actor, action));
        assert!(!change(
            &mut game,
            actor,
            GearAction::Quickslot {
                slot: 49,
                ability: 11,
                item: None
            }
        ));
        assert_eq!(game.world.interface().quickbars[&actor].slots[&(0, 49)].ability, 5);
        assert!(change(
            &mut game,
            actor,
            GearAction::Quickslot {
                slot: 49,
                ability: 0,
                item: None
            }
        ));
        assert!(!apply(game.world.ecs_mut(), actor, action).done);
    }

    #[test]
    fn only_a_matching_receipt_flashes_the_native_inventory_once() {
        let mut w = Rules::default();
        let actor = w.hero();
        selection::set_selection_list(&mut w, &[actor], true);
        let tree = SharedTree::default();
        w.ecs_mut().insert_resource(tree.clone());
        let mut state = paragon_coop::Snapshot {
            actor: Some(321),
            ..default()
        };
        enqueue(&mut w, actor, GearAction::Unequip { item: 4, marker: 7 });
        let sent = request(w.ecs_mut(), Some(actor), &state).unwrap();
        assert_ne!(sent.seq, 0);
        assert_eq!(sent.caster, state.actor);
        state.equipment = Some((
            sent.seq + 1,
            EquipmentResult {
                done: false,
                sound_row: Some(0x11),
                flash_full: true,
            },
        ));
        assert!(request(w.ecs_mut(), Some(actor), &state).is_none());
        assert!(tree.lock().invokes.is_empty());
        state.equipment = Some((
            sent.seq,
            EquipmentResult {
                done: false,
                sound_row: Some(0x11),
                flash_full: true,
            },
        ));
        for _ in 0..3 {
            assert!(request(w.ecs_mut(), Some(actor), &state).is_none());
        }
        assert_eq!(tree.lock().invokes.len(), 1);
        assert_eq!(tree.lock().gui_sounds.as_slice(), &[0x11]);
        assert_eq!(feedback(w.ecs()), Some("Inventory full. Item still equipped."));
        clear(w.ecs_mut());
        assert!(feedback(w.ecs()).is_none());
    }

    #[test]
    fn menu_actions_do_not_follow_a_changed_companion() {
        let mut w = Rules::default();
        let actor = w.hero();
        selection::set_selection_list(&mut w, &[actor], true);
        let tree = SharedTree::default();
        assert!(consume(&mut w, &tree, "SelectedChar.SwitchWeaponSet", ""));
        assert_eq!(take(w.ecs_mut(), Some(actor)), Some(GearAction::SwapWeapons));
        enqueue(&mut w, actor, GearAction::SwapWeapons);
        assert!(take(w.ecs_mut(), Some(777)).is_none());
        assert!(w.ecs().resource::<Pending>().edits.is_empty());
    }
}
