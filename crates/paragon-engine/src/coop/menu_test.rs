//! Opt-in smoke test for two disposable screenshot windows. Exercise the same
//! menu requests as the native GUI, without sending input to the user's desktop.
use super::{Hosting, Leaving, Mode, Settings, status::Notice};
use crate::ui::gui::SharedTree;
use bevy::prelude::*;
use bevy::render::view::screenshot::{Screenshot, save_to_disk};
use paragon_core::gui::full_screen::Screen;
use std::time::Instant;

pub(super) fn install(app: &mut App, mode: &Mode) {
    if !app.world().contains_resource::<SharedTree>()
        || Settings::in_world(app.world()).startup.screenshot.is_none()
        || std::env::var("PARAGON_COOP_PAIR").as_deref() != Ok("1")
        || std::env::var("PARAGON_COOP_TEST_INPUT").as_deref() != Ok("1")
    {
        return;
    }
    let desktop = match std::env::var("PARAGON_COOP_TEST_MENU").as_deref() {
        Ok("desktop") => true,
        Ok("return") => false,
        _ => return,
    };
    match mode {
        Mode::Solo => {}
        Mode::Guest(..) => {
            app.add_systems(Last, capture);
        }
        Mode::Host(_) => {
            let mut began = None;
            let mut step = 0;
            app.add_systems(Last, move |host: Option<Res<Hosting>>, tree: Res<SharedTree>| {
                let Some(host) = host else { return };
                if host.preferred.is_none() || host.connection.is_none() {
                    return;
                }
                let elapsed = began.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
                match step {
                    0 if elapsed >= 3.0 => tree.lock().full_screens.show_and_push(Screen::MainMenu),
                    1 if elapsed >= 6.0 => tree.lock().full_screens.pop(),
                    2 if elapsed >= 10.0 => tree.lock().full_screens.show_and_push(Screen::MainMenu),
                    3 if elapsed >= 13.0 && desktop => tree.lock().quit = true,
                    3 if elapsed >= 13.0 => tree.lock().to_start_menu = true,
                    _ => return,
                }
                eprintln!("NATIVE menu step {step}");
                step += 1;
            });
        }
    }
}

fn capture(
    mut commands: Commands,
    settings: Res<Settings>,
    leaving: Option<Res<Leaving>>,
    notice: Option<Res<Notice>>,
    mut state: Local<Option<(&'static str, Instant, bool)>>,
) {
    let Some((path, _)) = &settings.startup.screenshot else {
        return;
    };
    let label = if leaving.is_some() {
        "ended"
    } else if notice
        .as_deref()
        .is_some_and(|n| n.0.as_ref() == "Player 1 is in a menu" || n.0.as_ref() == "Player 1 paused the game")
    {
        "menu"
    } else if notice
        .as_deref()
        .is_some_and(|n| n.0.contains("enemy") || n.0.starts_with("Target"))
    {
        "target"
    } else if state.is_some() && notice.is_none() {
        "resumed"
    } else {
        return;
    };
    if state.as_ref().is_none_or(|(previous, _, _)| *previous != label) {
        *state = Some((label, Instant::now(), false));
    }
    if let Some((_, since, taken)) = state.as_mut()
        && !*taken
        && since.elapsed().as_secs_f32() >= if label == "target" { 0.6 } else { 1.25 }
    {
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(format!("{path}-{label}.png")));
        *taken = true;
    }
}
