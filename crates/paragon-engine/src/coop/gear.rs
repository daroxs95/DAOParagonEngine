//! The local movies only describe the edit. The host resolves the assigned character
//! and item from its own roster and inventory, then calls the native GUI handlers.
use crate::{scripting::rules, ui::gui::SharedTree};
use bevy::prelude::*;
use paragon_coop::GearAction;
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
        "SelectedChar.EquipItem" | "SelectedChar.UnequipItem" => {
            let mut fields = args.split_whitespace();
            let raw = fields.next()?.parse::<i64>().ok()?;
            if !(i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(&raw) {
                return None;
            }
            let item = raw as u32;
            let marker = marker(w, item)?;
            if name == "SelectedChar.UnequipItem" {
                return Some(GearAction::Unequip { item, marker });
            }
            let slot = fields.next().unwrap_or("255").parse::<u8>().ok()?;
            (slot < 20 || slot == u8::MAX).then_some(GearAction::Equip { item, marker, slot })
        }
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
        "SelectedChar.EquipItem"
            | "SelectedChar.UnequipItem"
            | "SelectedChar.SwitchWeaponSet"
            | "SelectedChar.SwitchWeaponSetNow"
            | "SelectedChar.SetQuickslot"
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

fn change(game: &mut Game<'_>, actor: u32, action: GearAction) -> bool {
    let w = &*game.world;
    let Some(c) = w.creature(actor) else {
        return false;
    };
    if effects_flags(w, game.tables, actor) & FLAG_DISABLE_INPUT != 0 {
        return false;
    }
    match action {
        GearAction::Equip { item, marker, slot } => {
            if !c.gear.can_change_equipment || (slot >= 20 && slot != u8::MAX) {
                return false;
            }
            let Some(item) = resolve(w, actor, item, marker, false) else {
                return false;
            };
            // Native Equip can remove ammunition and weapons before validating
            // a destination slot. Reject invalid requests ahead of those effects.
            let (Some(data), Some(wearer)) = (w.item(item), w.get(actor)) else {
                return false;
            };
            let mask = bitm_base::equippable_slots(game.tables, data.base_item)
                & items::can_use::available_slots(game.tables, &wearer.tag);
            if mask == 0 || (slot != u8::MAX && mask & (1 << slot) == 0) {
                return false;
            }
            items::equip_item_gui(game, actor, item, i32::from(slot)).done
        }
        GearAction::Unequip { item, marker } => {
            if !c.gear.can_change_equipment {
                return false;
            }
            let Some(item) = resolve(w, actor, item, marker, true) else {
                return false;
            };
            items::unequip_item_gui(game, actor, item).done
        }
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

pub(super) fn apply(world: &mut World, actor: u32, action: GearAction) -> bool {
    if !rules::has_rules(world) || !GuestControlled::owns(rules::rules(world), actor) {
        return false;
    }
    if matches!(
        action,
        GearAction::LevelUp { .. } | GearAction::AutoLevelUp | GearAction::SetAutoLevel { .. }
    ) {
        return super::leveling::apply(world, actor, action);
    }
    rules::with_game(world, |f| change(&mut f.game, actor, action)).unwrap_or(false)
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
        let action = parse(&w, actor, "SelectedChar.EquipItem", &format!("{item} 4")).unwrap();
        let invalid = parse(&w, actor, "SelectedChar.EquipItem", &format!("{item} 2")).unwrap();
        let mut game = Game::bare(&mut w);
        game.tables = &Tables;
        assert!(!change(&mut game, actor, invalid));
        assert!(game.world.party_backpack().contains(&item));
        assert!(change(&mut game, actor, action));
        assert_eq!(game.world.holdings(actor).unwrap().equipped.get(&4), Some(&item));
        let other = game.world.add(ObjectType::Creature, "other", "", actor, Position::ZERO);
        assert_eq!(resolve(game.world, other, item, expected, true), None);
        assert_eq!(resolve(game.world, actor, second, expected, true), None);
        assert!(!change(&mut game, actor, action));
        let remove = parse(game.world, actor, "SelectedChar.UnequipItem", &item.to_string()).unwrap();
        assert!(change(&mut game, actor, remove));
        assert!(game.world.party_backpack().contains(&item));
        assert!(!change(&mut game, actor, remove));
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
        assert!(!apply(game.world.ecs_mut(), actor, action));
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
