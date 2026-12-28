//! Co-op notices use the native ribbon. Only its movie sees the request to animate.
use super::party::{self, GuestView};
use crate::scripting::rules;
use bevy::prelude::*;
use paragon_core::gui::GameMode;
use std::sync::Arc;

fn blocked(mode: GameMode) -> &'static str {
    match mode {
        GameMode::Gui => "Player 1 is in a menu",
        GameMode::Dialog => "Player 1 is in dialogue",
        GameMode::Movie | GameMode::Cutscene => "Cutscene in progress",
        GameMode::CharGen => "Player 1 is in character setup",
        GameMode::PartyPicker => "Player 1 is choosing the party",
        GameMode::Dead => "The party has fallen",
        GameMode::Loading => "Player 1 is loading",
        GameMode::Pregame => "Session ended",
        _ => "Waiting for Player 1",
    }
}

fn target_label(name: &str) -> String {
    let mut chars = name.chars().filter(|c| !c.is_control());
    let clean: String = chars.by_ref().take(23).collect();
    let suffix = if chars.next().is_some() { "…" } else { "" };
    format!("Target  ·  {}{suffix}", clean.trim())
}

pub(super) fn message(world: &World, guest: &GuestView) -> String {
    if party::loading(world) {
        return blocked(GameMode::Loading).into();
    }
    let rules = rules::rules(world);
    let mode = rules.game_mode_controller().mode();
    if !mode.is_explore_or_combat() {
        return blocked(mode).into();
    }
    if rules.paused() {
        if guest.tactical_pause {
            return String::new();
        }
        return "Player 1 paused the game".into();
    }
    if !guest.status.is_empty() {
        return guest.status.into();
    }
    guest.target.as_deref().map(target_label).unwrap_or_default()
}

#[derive(Resource, Clone, PartialEq)]
pub(crate) struct Notice(pub(super) Arc<str>);

pub(super) fn show(world: &mut World, text: &str) {
    if text.is_empty() {
        world.remove_resource::<Notice>();
    } else if world.get_resource::<Notice>().is_none_or(|n| n.0.as_ref() != text) {
        world.insert_resource(Notice(text.into()));
    }
}

#[cfg(feature = "gui")]
mod native {
    use super::*;
    use paragon_gui::player::{ExternalValue, Gui};

    /// Keep a copy of the real localized string, including the player's language.
    struct Ribbon {
        field: String,
        original: String,
    }

    impl Ribbon {
        fn find(gui: &mut Gui) -> Option<Self> {
            // The PC movie has an unnamed wrapper between PauseIndicator_mc and Text_mc.
            // Restrict writes to this indicator, even if the layer has other text clips.
            let clip = gui.find_clip_path("Text_mc")?;
            if !clip.split('.').any(|s| s == "PauseIndicator_mc") {
                return None;
            }
            let field = format!("{clip}.TextField.text");
            let ExternalValue::String(original) = gui.get_variable(&field) else {
                return None;
            };
            if original.is_empty() {
                return None;
            }
            Some(Self { field, original })
        }
    }

    #[derive(Default)]
    pub(crate) struct Hud {
        ribbon: Option<Ribbon>,
    }

    impl Hud {
        /// Only play the animation if the text field resolved and accepted the notice.
        pub(crate) fn update(&mut self, gui: &mut Gui, notice: Option<&Notice>, paused: bool) -> bool {
            if let Some(n) = notice {
                if self.ribbon.is_none() {
                    self.ribbon = Ribbon::find(gui);
                }
                if let Some(ribbon) = &self.ribbon
                    && gui.enforce_variable(&ribbon.field, ExternalValue::String(n.0.to_string()))
                {
                    return true;
                }
                // Flash can recreate the child on a load or interface switch.
                self.ribbon = None;
            } else if paused && let Some(ribbon) = self.ribbon.take() {
                // Restore on a genuine pause. Restoring sooner would flash the word
                // "Paused" during the exit animation while the player is moving.
                gui.enforce_variable(&ribbon.field, ExternalValue::String(ribbon.original));
            }
            false
        }
    }
}

#[cfg(feature = "gui")]
pub(crate) use native::Hud;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_native_notice_without_any_custom_ui_entities() {
        let mut world = World::new();
        show(&mut world, blocked(GameMode::Gui));
        let menu = world.resource::<Notice>().clone();
        show(&mut world, blocked(GameMode::Gui));
        assert!(Arc::ptr_eq(&menu.0, &world.resource::<Notice>().0));
        show(&mut world, blocked(GameMode::Dialog));
        assert_eq!(world.resource::<Notice>().0.as_ref(), blocked(GameMode::Dialog));
        // Bevy also tracks resource entities. Only UI nodes and text would draw an overlay.
        assert_eq!(world.query::<&Node>().iter(&world).count(), 0);
        assert_eq!(world.query::<&Text>().iter(&world).count(), 0);
        show(&mut world, "");
        assert!(!world.contains_resource::<Notice>());
        assert_eq!(target_label("Wolf\n"), "Target  ·  Wolf");
        assert_eq!(
            target_label(&"x\n".repeat(300)),
            format!("Target  ·  {}…", "x".repeat(23))
        );
    }
}
