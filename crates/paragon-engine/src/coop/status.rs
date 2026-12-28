//! Show short co-op notices even if a fullscreen window hides its title bar.
use super::party::{self, GuestView};
use crate::scripting::rules;
use bevy::{picking::Pickable, prelude::*};
use paragon_core::gui::GameMode;

fn blocked(mode: GameMode) -> &'static str {
    match mode {
        GameMode::Gui => "Player 1 is in a menu",
        GameMode::Dialog => "Player 1 is in a conversation",
        GameMode::Movie | GameMode::Cutscene => "Player 1 is watching a scene",
        GameMode::CharGen => "Player 1 is editing a character",
        GameMode::PartyPicker => "Player 1 is choosing the party",
        GameMode::Dead => "The party has fallen",
        GameMode::Loading => "Player 1 is loading the area",
        _ => "Waiting for Player 1 to resume",
    }
}

fn target_label(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).take(48).collect();
    format!("Target  ·  {}", clean.trim())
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
        return "Game paused by Player 1".into();
    }
    if !guest.status.is_empty() {
        return guest.status.into();
    }
    guest.target.as_deref().map(target_label).unwrap_or_default()
}

#[derive(Resource)]
struct Notice {
    root: Entity,
    text: String,
}

pub(super) fn show(world: &mut World, text: &str) {
    if let Some(notice) = world.get_resource::<Notice>() {
        if notice.text == text && world.get_entity(notice.root).is_ok() {
            return;
        }
        let root = notice.root;
        world.remove_resource::<Notice>();
        if let Ok(entity) = world.get_entity_mut(root) {
            entity.despawn();
        }
    }
    if text.is_empty() {
        return;
    }
    // Draw on the game's normal UI camera. Neither the notice nor its container intercepts clicks.
    let root = world
        .spawn((
            Pickable::IGNORE,
            GlobalZIndex(400),
            Node {
                position_type: PositionType::Absolute,
                top: Val::Percent(8.0),
                left: Val::Percent(15.0),
                right: Val::Percent(15.0),
                justify_content: JustifyContent::Center,
                ..default()
            },
            children![(
                Pickable::IGNORE,
                Text::new(text),
                TextFont {
                    font_size: bevy::text::FontSize::Px(16.0),
                    ..default()
                },
                TextColor(Color::srgb(1.0, 0.90, 0.68)),
                TextShadow::default(),
                BackgroundColor(Color::srgba(0.06, 0.04, 0.025, 0.88)),
                BorderColor::all(Color::srgba(0.74, 0.54, 0.25, 0.8)),
                Node {
                    border: UiRect::all(Val::Px(1.0)),
                    padding: UiRect::axes(Val::Px(14.0), Val::Px(5.0)),
                    ..default()
                }
            )],
        ))
        .id();
    world.insert_resource(Notice {
        root,
        text: text.to_owned(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notices_replace_one_another_without_stacking_or_remaining_after_play_resumes() {
        let mut world = World::new();
        show(&mut world, blocked(GameMode::Gui));
        let root = world.resource::<Notice>().root;
        show(&mut world, blocked(GameMode::Gui));
        assert_eq!(world.resource::<Notice>().root, root);
        show(&mut world, blocked(GameMode::Dialog));
        assert!(world.get_entity(root).is_err());
        assert_eq!(world.query::<&Text>().iter(&world).count(), 1);
        show(&mut world, "");
        assert_eq!(world.query::<&Text>().iter(&world).count(), 0);
        assert!(target_label(&"x\n".repeat(300)).len() < 100);
    }
}
