//! The native level-up movie previews each change locally. Only a confirmed,
//! bounded set of choices goes to the host, which validates it against its save.
use crate::{scripting, ui::gui::SharedTree};
use bevy::prelude::{Resource, World, warn};
use paragon_coop::{GearAction, MAX_TALENT_ID};
use paragon_core::{
    game::{abilities::held::Abilities, party::selection},
    game_modes::chargen::gui_char_gen_base::{
        self, AssignAbility, AssignAttribute, CHAR_GEN_END_HERO_EXIT, CharGenEnd,
    },
    gui::{GameMode, full_screen::Screen, levelup::Spending, quickbar::Quickbar, system::levelup_target},
    world::{
        World as Rules,
        properties::{self, set::CreatureProperties},
    },
};

#[derive(Default)]
struct Choices {
    attributes: [u8; 6],
    abilities: [i32; 16],
    specialization: i32,
}

impl Choices {
    fn attribute(&mut self, edit: AssignAttribute) -> bool {
        if !(1..=6).contains(&edit.attribute) {
            return false;
        }
        let value = &mut self.attributes[edit.attribute as usize - 1];
        let Some(next) = i32::from(*value)
            .checked_add(edit.points)
            .filter(|n| (0..=100).contains(n))
        else {
            return false;
        };
        *value = next as u8;
        true
    }

    fn ability(&mut self, edit: AssignAbility) -> bool {
        let Some(id) = edit.ability.checked_abs().filter(|n| (1..=MAX_TALENT_ID).contains(n)) else {
            return false;
        };
        let slots: &mut [i32] = match edit.specialization {
            0 => &mut self.abilities,
            1 => std::slice::from_mut(&mut self.specialization),
            _ => return false,
        };
        // Refund only this draft's choices. Keep the order of the rest, since
        // a later talent can depend on one picked earlier.
        if edit.ability < 0 {
            let Some(i) = slots.iter().position(|&n| n == id) else {
                return false;
            };
            slots.copy_within(i + 1.., i);
            slots[slots.len() - 1] = 0;
        } else {
            if slots.contains(&id) {
                return false;
            }
            let Some(slot) = slots.iter_mut().find(|n| **n == 0) else {
                return false;
            };
            *slot = id;
        }
        true
    }

    fn confirm(self) -> Option<GearAction> {
        let Self {
            attributes,
            abilities,
            specialization,
        } = self;
        (attributes != [0; 6] || abilities[0] != 0 || specialization != 0).then_some(GearAction::LevelUp {
            attributes,
            abilities,
            specialization,
        })
    }
}

/// Native assignment scripts update the actor immediately for prerequisites
/// and screen readback. Undo the preview before returning to replicated play,
/// including on Escape or if the host rejects or never receives the request.
#[derive(Resource)]
struct Preview {
    actor: u32,
    properties: CreatureProperties,
    abilities: Abilities,
    bar: Option<Quickbar>,
    choices: Choices,
}

fn finish(w: &mut Rules) -> Option<(u32, Choices)> {
    let draft = w.ecs_mut().remove_resource::<Preview>()?;
    let id = draft.actor;
    *w.properties_mut(id)? = draft.properties;
    *w.abilities_mut(id)? = draft.abilities;
    if let Some(bar) = draft.bar {
        w.interface_mut().quickbars.insert(id, bar);
    } else {
        w.interface_mut().quickbars.remove(&id);
    }
    properties::update_can_level_up(w, id);
    Some((id, draft.choices))
}

pub(super) fn close(world: &mut World) {
    if scripting::rules::has_rules(world) {
        finish(scripting::rules::rules_mut(world));
    }
    if let Some(tree) = world.get_resource::<SharedTree>() {
        let mut t = tree.lock();
        if t.up(Screen::LevelUp) {
            t.chargen_creature = None;
        }
    }
}

/// Some(false) leaves the native handler in charge of the movie. Creation
/// messages, other actors and save resets are never allowed through this route.
pub(super) fn consume(w: &mut Rules, tree: &SharedTree, name: &str, args: &str) -> Option<bool> {
    if matches!(
        name,
        "HideFullScreenGUI"
            | "HideFullScreenGUIMessage"
            | "PopGUIScreen"
            | "GameModeController.PopGUIScreen"
            | "PopGUIScreenMessage"
    ) && w.ecs().contains_resource::<Preview>()
        && tree.lock().full_screens.top() == Screen::LevelUp
    {
        finish(w);
        return Some(false);
    }
    let base = name.strip_prefix("GUICharGen.");
    if name != "GoToLevelUp" && !name.starts_with("GUILevelUp.") && base.is_none() {
        return None;
    }
    let actor = selection::controlled(w.party_state());
    if actor == w.hero() || w.creature(actor).is_none() {
        return Some(true);
    }
    let words: Vec<_> = args.split_whitespace().take(3).collect();
    let message = CharGenEnd::parse(&words);
    if name == "GoToLevelUp" {
        // The alert's flag prefers the controlled companion over its argument.
        let target = levelup_target(
            actor,
            w.interface().can_level_up.contains(&actor),
            message.mode != 0,
            Some(message.creature),
            |id| id == actor,
        );
        if target != Some(actor)
            || w.creature_dead(actor)
            || w.creature(actor).is_none_or(|c| c.combat.state().is_in_combat())
        {
            return Some(true);
        }
        if w.interface().auto_level_up_of(actor) != 0 {
            super::gear::enqueue(w, actor, GearAction::AutoLevelUp);
            return Some(true);
        }
        return Some(false);
    }
    let up = {
        let t = tree.lock();
        t.up(Screen::LevelUp) && t.levelup == actor
    };
    if message.creature != actor || !up {
        return Some(true);
    }
    let command = name.strip_prefix("GUILevelUp.").or(base)?;
    match command {
        "CharGenStart" if base.is_none() && message.mode == 1 => {
            finish(w);
            let (Some(properties), Some(abilities)) = (w.properties(actor), w.abilities(actor)) else {
                return Some(true);
            };
            let preview = Preview {
                actor,
                properties: properties.clone(),
                abilities: abilities.clone(),
                bar: w.interface().quickbars.get(&actor).cloned(),
                choices: Choices::default(),
            };
            w.ecs_mut().insert_resource(preview);
            Some(false)
        }
        "CharGenEnd" if base.is_none() && message.mode == 1 => {
            if let Some((id, choices)) = finish(w)
                && id == actor
                && message.exit == CHAR_GEN_END_HERO_EXIT
                && let Some(action) = choices.confirm()
            {
                super::gear::enqueue(w, actor, action);
            }
            Some(false)
        }
        "AutoLevelUp" => {
            finish(w);
            super::gear::enqueue(w, actor, GearAction::AutoLevelUp);
            Some(true)
        }
        _ => {
            let Some(mut preview) = w.ecs_mut().get_resource_mut::<Preview>() else {
                return Some(true);
            };
            let allow = preview.actor == actor
                && match command {
                    "CharGenAssignAttribute" => preview.choices.attribute(AssignAttribute::parse(&words)),
                    "CharGenAssignAbility" => preview.choices.ability(AssignAbility::parse(&words)),
                    "CharGenSelectLevelupClass" => base.is_none(),
                    _ => false,
                };
            Some(!allow)
        }
    }
}

/// The Character Record checkbox writes a token directly instead of sending
/// a movie message. Read back the native result so locked settings stay locked.
pub(crate) fn set_auto_level(w: &mut Rules, tree: &SharedTree, value: &str) {
    let actor = selection::controlled(w.party_state());
    let mut t = tree.lock();
    if actor == w.hero() || t.screens_creature() != Some(actor) {
        return;
    }
    let before = w.interface().auto_level_up_of(actor);
    t.set_auto_level(w, value);
    let after = w.interface().auto_level_up_of(actor);
    if before != after {
        super::gear::enqueue(w, actor, GearAction::SetAutoLevel { enabled: after == 1 });
    }
}

/// Called after gear::apply checks the live seat. The guest supplies no actor,
/// script name or event number. All costs and prerequisites use the host's data.
pub(super) fn apply(world: &mut World, actor: u32, action: GearAction) -> bool {
    if let GearAction::SetAutoLevel { enabled } = action {
        // A preference can be changed even when there are no points to spend.
        // Match Tree::set_auto_level without redirecting the host's selection.
        let w = scripting::rules::rules_mut(world);
        let current = w.interface().auto_level_up_of(actor);
        let setting = i32::from(enabled);
        if actor == w.hero()
            || w.creature(actor).is_none()
            || !w.interface().quickbars.contains_key(&actor)
            || !matches!(current, 0 | 1)
            || current == setting
        {
            return false;
        }
        w.interface_mut().auto_level_up.insert(actor, setting);
        return true;
    }
    scripting::rules::with_scripts(world, |w, install, cache, talks| {
        let data = scripting::install_data::InstallData::new(install, talks);
        if w.game_mode_controller().mode() != GameMode::Explore
            || w.hero() == actor
            || w.creature_dead(actor)
            || w.creature(actor).is_none_or(|c| c.combat.state().is_in_combat())
            || !properties::can_level_up(w, &data, actor)
        {
            return false;
        }
        let result = match action {
            GearAction::AutoLevelUp => {
                let module = w.module();
                let event = gui_char_gen_base::handle_message_auto_level_up_message(module, actor);
                scripting::event_now(w, install, cache, talks, module, event).map(|_| ())
            }
            GearAction::LevelUp {
                attributes,
                abilities,
                specialization,
            } => {
                if w.interface().auto_level_up_of(actor) == 2
                    || (specialization != 0
                        && !properties::open_specialisations(w, &data, actor).any(|id| id == specialization))
                {
                    return false;
                }
                let spend = Spending {
                    attributes: paragon_core::gui::levelup::ATTRIBUTES
                        .zip(attributes.map(i32::from))
                        .filter(|&(_, points)| points != 0)
                        .collect(),
                    abilities: abilities.into_iter().filter(|&id| id != 0).collect(),
                    specializations: (specialization != 0).then_some(specialization).into_iter().collect(),
                };
                scripting::spending::level_up(w, install, cache, talks, actor, &spend).map(|_| ())
            }
            _ => return false,
        };
        if let Err(reason) = result {
            warn!(actor, %reason, "Companion level up failed");
            return false;
        }
        true
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coop::gear;
    use paragon_core::{
        game::{combat::HEALTH, party::membership},
        gui::levelup::ATTRIBUTE_POINTS,
        math::Vec3,
        world::{properties::PropertyValue, state::object::ObjectType},
    };

    fn companion() -> (Rules, SharedTree, u32) {
        let mut w = Rules::default();
        let area = w.add(ObjectType::Area, "area", "", w.module(), Vec3::ZERO);
        let id = w.add(ObjectType::Creature, "companion", "", area, Vec3::ZERO);
        w.store_property(id, HEALTH, PropertyValue::Current, 15.0);
        w.store_property(id, ATTRIBUTE_POINTS, PropertyValue::Base, 3.0);
        membership::set_follower_state(&mut w, id, membership::ACTIVE);
        selection::set_selection_list(&mut w, &[id], true);
        let tree = SharedTree::default();
        tree.lock().levelup = id;
        tree.lock().full_screens.show_only(Screen::LevelUp);
        (w, tree, id)
    }

    #[test]
    fn native_levelup_sends_only_confirmed_net_changes_in_learning_order() {
        let (mut w, tree, id) = companion();
        for (command, args) in [
            ("GoToLevelUp", "0"),
            ("GUILevelUp.CharGenStart", "1"),
            ("GUILevelUp.CharGenAssignAttribute", "2 3"),
            ("GUICharGen.CharGenAssignAttribute", "2 -1"),
            ("GUILevelUp.CharGenAssignAbility", "301 0"),
            ("GUILevelUp.CharGenAssignAbility", "302 0"),
            ("GUICharGen.CharGenAssignAbility", "-301 0"),
            ("GUICharGen.CharGenAssignAbility", "303 0"),
            ("GUILevelUp.CharGenAssignAbility", "500 1"),
        ] {
            assert_eq!(
                consume(&mut w, &tree, command, &format!("{id} {args}")),
                Some(false),
                "{command}"
            );
        }
        assert_eq!(gear::take(w.ecs_mut(), Some(id)), None);
        let end = format!("{id} 1 1");
        assert_eq!(consume(&mut w, &tree, "GUILevelUp.CharGenEnd", &end), Some(false));
        assert_eq!(consume(&mut w, &tree, "GUILevelUp.CharGenEnd", &end), Some(false));
        let mut abilities = [0; 16];
        abilities[..2].copy_from_slice(&[302, 303]);
        assert_eq!(
            gear::take(w.ecs_mut(), Some(id)),
            Some(GearAction::LevelUp {
                attributes: [0, 2, 0, 0, 0, 0],
                abilities,
                specialization: 500,
            })
        );
        assert!(!w.ecs().contains_resource::<Preview>());
    }

    #[test]
    fn rejected_edits_and_cancellation_never_spend_the_companions_points() {
        let (mut w, tree, id) = companion();
        let hero = w.hero();
        for (command, args) in [
            ("GoToLevelUp", format!("{hero} 0")),
            ("GUILevelUp.Reset", String::new()),
            ("GUICharGen.Reset", String::new()),
            ("GUILevelUp.CharGenStart", format!("{id} 0")),
        ] {
            assert_eq!(consume(&mut w, &tree, command, &args), Some(true), "{command}");
        }
        let start = format!("{id} 1");
        let edit = format!("{id} 1 2");
        assert_eq!(consume(&mut w, &tree, "GUILevelUp.CharGenStart", &start), Some(false));
        for args in [format!("{hero} 1 1"), format!("{id} 1 -1"), format!("{id} 7 1")] {
            assert_eq!(
                consume(&mut w, &tree, "GUILevelUp.CharGenAssignAttribute", &args),
                Some(true)
            );
        }
        assert_eq!(
            consume(&mut w, &tree, "GUILevelUp.CharGenAssignAttribute", &edit),
            Some(false)
        );
        w.store_property(id, ATTRIBUTE_POINTS, PropertyValue::Base, 1.0);
        assert_eq!(
            consume(&mut w, &tree, "GUILevelUp.CharGenEnd", &format!("{id} 1 0")),
            Some(false)
        );
        assert_eq!(w.property(id, ATTRIBUTE_POINTS, PropertyValue::Base), 3.0);
        assert_eq!(gear::take(w.ecs_mut(), Some(id)), None);
        assert_eq!(consume(&mut w, &tree, "GUILevelUp.CharGenStart", &start), Some(false));
        assert_eq!(
            consume(&mut w, &tree, "GUILevelUp.CharGenAssignAttribute", &edit),
            Some(false)
        );
        close(w.ecs_mut());
        assert!(!w.ecs().contains_resource::<Preview>());
        assert_eq!(gear::take(w.ecs_mut(), Some(id)), None);
    }

    #[test]
    fn checkbox_changes_only_the_assigned_companions_editable_preference() {
        let (mut w, tree, id) = companion();
        let hero = w.hero();
        w.interface_mut().quickbars.entry(id).or_default();
        tree.lock().members.push(Default::default());
        tree.lock().members[0].id = hero;
        set_auto_level(&mut w, &tree, "1");
        assert_eq!(gear::take(w.ecs_mut(), Some(id)), None);
        tree.lock().members[0].id = id;
        set_auto_level(&mut w, &tree, "1");
        let action = GearAction::SetAutoLevel { enabled: true };
        assert_eq!(gear::take(w.ecs_mut(), Some(id)), Some(action));
        let (mut host, _, target) = companion();
        host.interface_mut().quickbars.entry(target).or_default();
        host.interface_mut().auto_level_up.insert(target, 2);
        assert!(!apply(host.ecs_mut(), target, action));
        assert_eq!(host.interface().auto_level_up_of(target), 2);
        host.interface_mut().auto_level_up.insert(target, 0);
        assert!(apply(host.ecs_mut(), target, action));
        assert_eq!(host.interface().auto_level_up_of(target), 1);
        assert!(!apply(host.ecs_mut(), target, action));
    }

    #[test]
    fn automatic_level_up_queues_one_native_request_instead_of_a_local_spend() {
        let (mut w, tree, id) = companion();
        w.interface_mut().quickbars.entry(id).or_default();
        w.interface_mut().auto_level_up.insert(id, 1);
        assert_eq!(consume(&mut w, &tree, "GoToLevelUp", &format!("{id} 0")), Some(true));
        assert_eq!(gear::take(w.ecs_mut(), Some(id)), Some(GearAction::AutoLevelUp));
        assert!(!w.ecs().contains_resource::<Preview>());
    }
}
