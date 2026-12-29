//! Player 2 browses local game screens. Only validated companion orders go to Player 1.
use crate::{input::KeyMessage, scripting::rules, ui::gui::SharedTree};
use bevy::prelude::*;
use paragon_coop::Input;
use paragon_core::{
    game::party::selection,
    gui::{GameMode, full_screen::Screen},
    world::World as Rules,
};
use std::time::{Duration, Instant};

pub(super) fn hotkey(keys: &ButtonInput<KeyCode>, top: Screen) -> Option<KeyMessage> {
    if keys.just_pressed(KeyCode::Escape) {
        return Some(if top == Screen::None {
            KeyMessage::ToggleScreen(Screen::MainMenu.name())
        } else {
            KeyMessage::PopGUIScreen
        });
    }
    if top != Screen::None && !top.book() {
        return None;
    }
    [
        (KeyCode::KeyM, Screen::Map),
        (KeyCode::KeyP, Screen::SpellsTalents),
        (KeyCode::KeyK, Screen::Skills),
        (KeyCode::KeyC, Screen::CharacterRecord),
        (KeyCode::KeyI, Screen::Inventory),
        (KeyCode::KeyJ, Screen::Journal),
    ]
    .into_iter()
    .find(|(k, _)| keys.just_pressed(*k))
    .map(|(_, screen)| KeyMessage::ToggleScreen(screen.name()))
}

/// The quickbar needs native drag and drop, and the party bar its select-all button.
/// Consume their commands before they reach the local rules engine.
pub(crate) fn interactive(movie: &str) -> bool {
    matches!(
        movie,
        "navbar"
            | "quickbar"
            | "portraits"
            | "levelup"
            | "minimap"
            | "bookfront"
            | "bookback"
            | "map"
            | "abilities"
            | "characterrecord"
            | "inventory"
            | "journal"
            | "itemexamine"
            | "mainmenu"
            | "optionsmenu"
            | "popuplayer"
            | "conversation"
    )
}

pub(super) fn open(world: &World) -> bool {
    world
        .get_resource::<SharedTree>()
        .is_some_and(|tree| tree.lock().any_screen())
        || (rules::has_rules(world)
            && matches!(
                rules::rules(world).game_mode_controller().mode(),
                GameMode::Gui | GameMode::CharGen
            ))
}

pub(super) fn close(world: &mut World) {
    super::leveling::close(world);
    world.remove_resource::<Talent>();
    super::gear::clear(world);
    if let Some(tree) = world.get_resource::<SharedTree>().cloned()
        && rules::has_rules(world)
        && open(world)
    {
        tree.lock()
            .handle_message_hide_full_screen_gui_message(rules::rules_mut(world), true);
    }
}

#[derive(Resource)]
struct Talent {
    actor: u32,
    id: i32,
    clicked: Instant,
}

/// Never send a buffered click from a different actor, load or pause.
pub(super) fn take_talent(world: &mut World, actor: Option<u32>, keys: Input) -> Input {
    if let Some(talent) = world.remove_resource::<Talent>()
        && actor == Some(talent.actor)
        && talent.clicked.elapsed() < Duration::from_secs(2)
        && !keys.changes_party()
    {
        return Input {
            ability: true,
            talent: Some(talent.id),
            ..Default::default()
        };
    }
    keys
}

fn allowed_screen(name: &str) -> bool {
    matches!(
        Screen::named(name),
        Some(
            Screen::MainMenu
                | Screen::Map
                | Screen::Skills
                | Screen::SpellsTalents
                | Screen::Inventory
                | Screen::CharacterRecord
                | Screen::Journal
                | Screen::ItemExamine
                | Screen::Options
                | Screen::PopupLayer
        )
    )
}

/// Both synchronous movie calls and posted messages pass through here. Consume
/// actions that could fork the guest's copy of the campaign before local dispatch.
pub(crate) fn consume(w: &mut Rules, tree: &SharedTree, message: &str) -> bool {
    let (path, args) = message.split_once(' ').unwrap_or((message, ""));
    let name = path.strip_prefix("GUI.").unwrap_or(path);
    if super::dialogue::consume(w.ecs_mut(), name, args) {
        return true;
    }
    if let Some(result) = super::leveling::consume(w, tree, name, args) {
        return result;
    }
    if super::gear::consume(w, tree, name, args) {
        return true;
    }
    if matches!(
        name,
        "ToggleFullScreenGUIMessage" | "PopGUIScreenMessage" | "SetFullScreenGUI"
    ) && std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("guest")
    {
        eprintln!("NATIVE menu command {message}");
    }
    match name {
        "Party.ToggleFullPartySelectMessage" | "ToggleFullPartySelectMessage" => {
            if let Some(mut guest) = w.ecs_mut().get_resource_mut::<super::controls::GuestControls>() {
                guest.select_all_clicked();
            }
            true
        }
        "ToggleFullScreenGUI"
        | "ToggleFullScreenGUIMessage"
        | "SetFullScreenGUIMessage"
        | "SetFullScreenGUI"
        | "GameModeController.PushGUIScreen"
        | "PushGUIScreenMessage" => !allowed_screen(args),
        "GameModeController.ExitToStartMenu"
        | "GameModeController.ExitToStartMenuMessage"
        | "GameModeController.ShutDownToStartMenuMessage" => {
            if w.ecs().get_resource::<super::controls::GuestControls>().is_some_and(|c| c.in_place) {
                // This window owns a front end. Let the usual handler unload the guest world.
                return false;
            }
            tree.lock().quit = true;
            true
        }
        "GameModeController.PerformAbility" | "GameModeController.PerformAbilityMessage" => {
            let actor = selection::controlled(w.party_state());
            let mut fields = args.split_whitespace();
            let id = fields.next().and_then(|v| v.parse::<i32>().ok());
            let caster = fields.next().and_then(|v| v.parse::<i64>().ok());
            let item = fields.next().and_then(|v| v.parse::<i64>().ok());
            if let Some(id) = id.filter(|id| (1..=paragon_coop::MAX_TALENT_ID).contains(id))
                && w.abilities(actor).is_some_and(|a| a.holds(id))
                && caster.is_none_or(|v| v == i64::from(actor) || v == -1 || v == 0)
                && item.is_none_or(|v| matches!(v, 0 | -1 | 4294967295))
                && tree.lock().abilities_up()
            {
                w.ecs_mut().insert_resource(Talent {
                    actor,
                    id,
                    clicked: Instant::now(),
                });
                tree.lock().handle_message_hide_full_screen_gui_message(w, true);
            }
            true
        }
        // Use the ordinary inventory handler, which routes the typed move
        // to the owner of the campaign before it touches the local world.
        "SelectedChar.EquipItem" | "SelectedChar.UnequipItem" => false,
        // Display hooks, tooltips, read-only inventory filters and book navigation.
        "PopGUIScreen"
        | "StartDragging"
        | "StopDragging"
        | "GameModeController.PopGUIScreen"
        | "PopGUIScreenMessage"
        | "HideFullScreenGUI"
        | "HideFullScreenGUIMessage"
        | "HideGUIScreen"
        | "GameModeController.HideGUIScreen"
        | "HideGuiScene"
        // The Escape menu opens this confirmation before it sends QuitGame or ExitToStartMenu.
        | "ShowDialogBox"
        | "DialogBoxClosed"
        | "DialogBoxClosedMessage"
        | "GameModeController.FindAbilityChains"
        | "SelectNextCharacterMessage"
        | "SelectPreviousCharacterMessage"
        | "SelectNextCharacter"
        | "SelectPreviousCharacter"
        | "GUIInventory.SetItemListFilter"
        | "GUIInventory.SetBackpackSort"
        | "GUIItemExamine.ShowItemExamine"
        // Local UI preferences. Each player can expand and unlock their
        // own bar without altering the other player's layout.
        | "Party.QuickbarLocked"
        | "Party.QuickbarExpandValue"
        | "Player.MapZoom"
        | "Player.LegendVisible"
        | "Area.OnMinimapScaleChanged"
        | "UpdateFloatyLayerStageSize"
        | "InvokeCallback"
        | "InvokeCallbackMessage"
        | "GameModeController.InvokeCallbackMessage"
        | "ShowBookContents"
        | "ShowBookFront"
        | "HideBookFront"
        | "HideBookBack" => false,
        _ if name.starts_with("GUIBookback.")
            || name.starts_with("GUIPopupLayer.")
            || name.starts_with("Paperdoll.")
            || name.starts_with("GUITooltips.")
            || name.starts_with("Options.")
            || name.starts_with("GUIOptions.")
            || name.starts_with("GUIJournal.")
            || name.starts_with("Journal.")
            || name.starts_with("SetCursor") =>
        {
            false
        }
        _ if name.starts_with("SaveLoad.")
            || name.contains("SaveGame")
            || name.contains("LoadGame")
            || name == "LoadModule"
            || name.contains("LevelUp")
            || name.starts_with("Container.")
            || name.starts_with("SelectedChar.")
            || name.starts_with("GameModeController.")
            || name.starts_with("GameModeExplore.")
            || name.starts_with("Party.") =>
        {
            true
        }
        // Do not suppress the engine's own load and HUD setup messages.
        _ => tree.lock().any_screen(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guest_can_confirm_quitting_and_return_to_an_existing_title_window() {
        let mut w = Rules::default();
        let tree = SharedTree::default();
        tree.lock().full_screens.show_only(Screen::MainMenu);
        super::super::controls::activate(w.ecs_mut(), true);
        assert!(interactive("mainmenu") && interactive("popuplayer"));
        for message in [
            "GUI.ShowDialogBox",
            "GUI.InvokeCallback mainmenu _root.DialogBoxCallback0 1",
            "GUI.DialogBoxClosed",
            "GameModeController.ExitToStartMenu",
        ] {
            assert!(!consume(&mut w, &tree, message), "{message}");
        }
        assert!(!tree.lock().quit);
        assert!(consume(&mut w, &tree, "SaveLoad.SaveGame 1"));
    }

    #[test]
    fn guest_can_open_books_and_escape_without_exposing_campaign_actions() {
        let mut w = Rules::default();
        let tree = SharedTree::default();
        tree.lock().front_end = 2;
        for (key, screen) in [
            (KeyCode::Escape, Screen::MainMenu),
            (KeyCode::KeyM, Screen::Map),
            (KeyCode::KeyP, Screen::SpellsTalents),
            (KeyCode::KeyK, Screen::Skills),
            (KeyCode::KeyI, Screen::Inventory),
            (KeyCode::KeyC, Screen::CharacterRecord),
            (KeyCode::KeyJ, Screen::Journal),
        ] {
            let mut keys = ButtonInput::default();
            keys.press(key);
            assert_eq!(
                hotkey(&keys, Screen::None),
                Some(KeyMessage::ToggleScreen(screen.name()))
            );
            assert!(!consume(
                &mut w,
                &tree,
                &format!("ToggleFullScreenGUIMessage {}", screen.name())
            ));
        }
        let mut esc = ButtonInput::default();
        esc.press(KeyCode::Escape);
        assert_eq!(hotkey(&esc, Screen::Map), Some(KeyMessage::PopGUIScreen));
        assert!(!consume(&mut w, &tree, "Party.QuickbarLocked 0"));
        assert!(!consume(&mut w, &tree, "Party.QuickbarExpandValue 1"));
        for message in [
            "Party.HoldPositions 1",
            "SaveLoad.SaveGame 1",
            "GameModeController.PushGUIScreen SaveLoad",
            "GameModeController.PerformUseObject 1 2 3",
            "GUI.SelectedChar.DropItem 3",
            "ToggleFullScreenGUIMessage WorldMap",
            "SetFullScreenGUI LevelUp",
            "LoadModule Other",
        ] {
            assert!(consume(&mut w, &tree, message), "{message}");
        }
        assert!(!tree.lock().quit);
        assert!(consume(&mut w, &tree, "GameModeController.ExitToStartMenu"));
        assert!(tree.lock().quit);
    }

    #[test]
    fn guest_talent_click_cannot_be_replayed_or_redirected() {
        let mut world = World::new();
        let queue = |w: &mut World| {
            w.insert_resource(Talent {
                actor: 2,
                id: 8,
                clicked: Instant::now(),
            });
        };
        queue(&mut world);
        assert!(take_talent(&mut world, Some(3), Input::default()).talent.is_none());
        queue(&mut world);
        assert!(take_talent(&mut world, None, Input::default()).talent.is_none());
        for request in [
            Input {
                selection: Some(0b0110),
                ..default()
            },
            Input {
                toggle_all: true,
                ..default()
            },
        ] {
            queue(&mut world);
            let sent = take_talent(&mut world, Some(2), request);
            assert!(sent.changes_party() && sent.talent.is_none());
        }
        queue(&mut world);
        let sent = take_talent(&mut world, Some(2), Input::default());
        assert_eq!(sent.talent, Some(8));
        assert!(sent.ability);
        assert!(take_talent(&mut world, Some(2), Input::default()).talent.is_none());
    }
}
