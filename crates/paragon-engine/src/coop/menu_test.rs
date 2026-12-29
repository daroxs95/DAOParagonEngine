//! Opt-in smoke tests for disposable screenshot windows. Exercise the same
//! menu requests as the native GUI, without sending input to the user's desktop.
use super::{Hosting, Leaving, Mode, Settings, status::Notice};
use crate::ui::gui::SharedTree;
use bevy::prelude::*;
use bevy::render::view::screenshot::{Screenshot, save_to_disk};
use paragon_core::gui::full_screen::Screen;
use std::time::Instant;

pub(super) fn install(app: &mut App, mode: &Mode) {
    let settings = Settings::in_world(app.world());
    if !app.world().contains_resource::<SharedTree>() || settings.startup.screenshot.is_none() {
        return;
    }
    let input = std::env::var("PARAGON_COOP_TEST_INPUT");
    if input.as_deref() == Ok("0")
        && matches!(mode, Mode::Guest(..))
        && std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("scene")
        && std::env::var("PARAGON_COOP_PAIR").as_deref() != Ok("1")
        && super::scratch(settings).is_ok()
    {
        // Queue before the platform captures the final drawable, like a normal screenshot.
        app.add_systems(Last, capture_scene.in_set(crate::frame::LastPhase::Screenshot));
        return;
    }
    if input.as_deref() != Ok("1") {
        return;
    }
    if matches!(mode, Mode::Solo) && std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("join") {
        let original = Settings::in_world(app.world()).saves_dir.clone();
        let mut opened = None;
        let mut requested = false;
        app.add_systems(Last, move |world: &mut World| {
            use crate::ui::gui::dispatch;
            let tree = world.resource::<SharedTree>().clone();
            if requested && tree.lock().front_end == 0 && super::title::guest::root(world).is_none() {
                let restored = Settings::in_world(world).saves_dir == original
                    && !world.contains_resource::<super::controls::GuestControls>();
                eprintln!("NATIVE join title restored={restored}");
                requested = false;
                opened = None;
            }
            if requested
                || !world
                    .get_resource::<super::controls::GuestControls>()
                    .is_some_and(|c| c.in_place)
                || tree.lock().top() != Screen::MainMenu
            {
                return;
            }
            let since = opened.get_or_insert_with(|| {
                eprintln!("NATIVE join Escape menu open");
                Instant::now()
            });
            if since.elapsed().as_millis() >= 600 {
                let handled = dispatch::with_cx(world, &tree, |cx| {
                    dispatch::dispatch(cx, "GameModeController.ExitToStartMenuMessage")
                });
                requested = handled == Some(true) && tree.lock().to_start_menu;
                eprintln!("NATIVE join return requested={requested}");
            }
        });
        return;
    }
    if std::env::var("PARAGON_COOP_PAIR").as_deref() != Ok("1") {
        return;
    }
    let desktop = match std::env::var("PARAGON_COOP_TEST_MENU").as_deref() {
        Ok("gear") if super::scratch(Settings::in_world(app.world())).is_ok() => {
            match mode {
                Mode::Guest(..) => {
                    app.add_systems(Last, (capture_book, guest_unequip, capture_refusal));
                }
                Mode::Host(..) => {
                    app.add_systems(Last, save_and_reload);
                }
                Mode::Solo => {}
            }
            return;
        }
        Ok("targeting") if matches!(mode, Mode::Guest(..)) => {
            app.add_systems(Last, capture_aim);
            return;
        }
        Ok("guest" | "pointer") if matches!(mode, Mode::Guest(..)) => {
            app.add_systems(Last, capture_book);
            return;
        }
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
                if host.players.values().all(|p| p.preferred[0].is_none()) {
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

#[derive(Default)]
struct SceneStills {
    before: bool,
    began: Option<Instant>,
    shots: u8,
    ended: Option<Instant>,
    after: bool,
}

/// A separate client drives the interaction. Observe only the rendered guest,
/// after the frame's native camera and cutscene systems have run.
fn capture_scene(world: &mut World, mut stills: Local<SceneStills>) {
    use crate::camera::{CameraDriver, GameCamera};
    use crate::conversation::{cutscene::Cutscenes, dialogue::Dialogue};
    use paragon_core::game::party::selection;

    if stills.after {
        return;
    }
    let Some(camera) = world.get_resource::<GameCamera>() else {
        return;
    };
    let label = if world.contains_resource::<super::scene::Playback>() {
        stills.ended = None;
        let ms = stills.began.get_or_insert_with(Instant::now).elapsed().as_millis();
        match stills.shots {
            0 if ms >= 300 => {
                stills.shots = 1;
                "scene1"
            }
            1 if ms >= 1100 => {
                stills.shots = 2;
                "scene2"
            }
            _ => return,
        }
    } else {
        if !super::in_play(world) || !camera.is_placed() {
            return;
        }
        let rules = super::rules::rules(world);
        let actor = selection::controlled(rules.party_state());
        if rules.paused() || super::replica::host_id(world, actor).is_none() {
            return;
        }
        if stills.began.is_some() {
            if stills.ended.get_or_insert_with(Instant::now).elapsed().as_millis() < 500 {
                return;
            }
            stills.after = true;
            "after"
        } else if !stills.before {
            stills.before = true;
            "before"
        } else {
            return;
        }
    };
    let Some((path, _)) = &Settings::in_world(world).startup.screenshot else {
        return;
    };
    let path = std::path::Path::new(path);
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return;
    };
    let output = path.with_file_name(format!("{stem}-{label}.png"));
    let driver = world.get_resource::<CameraDriver>();
    let cut = world.get_resource::<Cutscenes>().and_then(|c| c.playing.as_ref());
    let speaker = world.get_resource::<Dialogue>().and_then(Dialogue::speaker);
    eprintln!(
        "NATIVE guest {label} driver={driver:?} placed={} eye={:?} heading={:.3} pitch={:.3} fov={:.2} cut={:?} time={:?} speaker={speaker:?}",
        camera.is_placed(),
        camera.eye(),
        camera.heading(),
        camera.pitch(),
        camera.fov_degrees(),
        cut.map(|c| &c.name),
        cut.map(|c| c.player.time()),
    );
    world.spawn(Screenshot::primary_window()).observe(save_to_disk(output));
}

/// Simulate a pick near the actor on the loaded area's own collision and walk grid.
/// The test never depends on which window has focus or on the desktop cursor.
pub(super) fn join_ground(world: &World, actor: u32) -> crate::input::UnderCursor {
    use crate::{
        input::UnderCursor,
        movement::{ground::Ground, walk::shown_grid_in, walkgrid::SceneOf},
        vector::ToGlam,
    };
    let w = super::rules::rules(world);
    let Some(place) = w.place(actor) else {
        return UnderCursor::Nothing;
    };
    let Some(ground) = world.get_resource::<Ground>() else {
        return UnderCursor::Nothing;
    };
    let install = world.resource::<crate::world::level::Install>();
    let tables = crate::scripting::install_data::InstallData::new(&install.0, None);
    let probe = paragon_core::world::placement::safe_probe(w, &tables, actor, false);
    let grid = shown_grid_in(world);
    let yaw = world.resource::<crate::camera::GameCamera>().heading();
    for radius in [2.5, 1.5, 0.8] {
        for i in 0..8 {
            let direction = Vec2::from_angle(yaw + std::f32::consts::FRAC_PI_4 * i as f32);
            let at = place.position.glam() + (direction * radius).extend(0.);
            if let Some(hit) = ground.ground_height(at.to_array())
                && (hit.point[2] - at.z).abs() <= 1.
                && grid.is_none_or(|g| {
                    g.is_location_safe_in(
                        Some(&SceneOf(Some(ground))),
                        paragon_core::math::Vec3::from_array(hit.point),
                        &probe,
                    )
                })
            {
                return UnderCursor::Ground {
                    at: Vec3::from_array(hit.point),
                    walkable: true,
                    can_move: true,
                };
            }
        }
    }
    eprintln!("NATIVE join no walkable ground near actor");
    UnderCursor::Nothing
}

// Run only on a disposable two-window profile. Drive the inventory through
// the same message as its movie, then check the native quicksave on disk.
fn gear_state(w: &paragon_core::world::World, actor: u32, at: &str) -> Option<u32> {
    let gear = &w.holdings(actor)?.equipped;
    eprintln!(
        "NATIVE gear {at} actor={actor} pack={}/{} belt={:?}",
        w.backpack_entries(actor),
        w.max_slots(actor),
        gear.get(&12)
    );
    gear.get(&12).copied()
}

fn guest_unequip(world: &mut World, mut start: Local<Option<Instant>>, mut requested: Local<bool>) {
    let tree = world.resource::<SharedTree>().clone();
    if *requested
        || tree.lock().top() != Screen::Inventory
        || start.get_or_insert_with(Instant::now).elapsed().as_secs() < 3
    {
        return;
    }
    *requested = true;
    let w = super::rules::rules_mut(world);
    let actor = paragon_core::game::party::selection::controlled(w.party_state());
    if let Some(id) = gear_state(w, actor, "guest-before") {
        eprintln!("NATIVE gear unequip={id} displayed={:?}", tree.lock().selected_char);
        use crate::ui::gui::dispatch;
        let handled = dispatch::with_cx(world, &tree, |cx| {
            dispatch::dispatch(cx, &format!("GUI.SelectedChar.UnequipItem {id}"))
        });
        eprintln!("NATIVE gear movie command handled={handled:?}");
    }
}

fn capture_refusal(
    mut commands: Commands,
    settings: Res<Settings>,
    notice: Option<Res<Notice>>,
    mut at: Local<Option<Instant>>,
    mut captured: Local<bool>,
) {
    if *captured
        || !notice.is_some_and(|n| n.0.starts_with("Inventory full"))
        || at.get_or_insert_with(Instant::now).elapsed().as_millis() < 350
    {
        return;
    }
    if let Some((path, _)) = &settings.startup.screenshot {
        *captured = true;
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(format!("{path}-refused.png")));
    }
}

#[derive(Default)]
struct SaveTest {
    start: Option<Instant>,
    actor: Option<u32>,
    belt: Option<u32>,
    step: u8,
}

fn save_and_reload(world: &mut World, mut test: Local<SaveTest>) {
    use super::{rules, save_slots, savegame};
    if !super::in_play(world) {
        return;
    }
    if test.actor.is_none() {
        test.actor = world
            .get_resource::<Hosting>()
            .and_then(|host| host.players.values().find_map(|p| p.preferred[0]));
    }
    let Some(actor) = test.actor else { return };
    let age = test.start.get_or_insert_with(Instant::now).elapsed().as_secs();
    match test.step {
        0 => {
            test.belt = gear_state(rules::rules(world), actor, "host-before");
        }
        1 if age >= 15 => {
            gear_state(rules::rules(world), actor, "host-presave");
            let asked = crate::save::saving::quicksave(world);
            eprintln!("NATIVE gear quicksave asked={asked}");
        }
        2 if age >= 19 => {
            let Ok(name) = std::fs::read_to_string(save_slots::last_played_file_in(world)) else {
                return;
            };
            if !name.to_lowercase().contains("quicksave") {
                return;
            }
            let loaded = savegame::open_in(world, name.trim()).expect("read test quicksave");
            let party = loaded.save.party.as_ref().unwrap();
            let worn = party
                .pool
                .iter()
                .find(|c| c.id == Some(actor))
                .and_then(|c| c.equipment.as_ref())
                .map(|items| items.iter().map(|i| i.id).collect::<Vec<_>>());
            let packed = party.backpack.iter().flatten().filter(|i| i.id == test.belt).count();
            eprintln!("NATIVE gear on-disk equipment={worn:?} belt-in-pack={packed}");
            savegame::loading::load_opened(world, loaded).expect("reload test quicksave");
        }
        3 if age >= 23 => {
            gear_state(rules::rules(world), actor, "host-reloaded");
            let packed = rules::rules(world)
                .party_backpack()
                .into_iter()
                .filter(|id| Some(*id) == test.belt)
                .count();
            eprintln!("NATIVE gear reloaded belt-in-pack={packed}");
        }
        _ => return,
    }
    test.step += 1;
}

/// Hit the native HUD on the 960 x 540 two-window test fixture. This only
/// changes the guest's simulated pointer, never the operating system cursor.
pub(super) fn pointer(elapsed: f32, targeting: bool, commands: &mut Commands, buttons: &mut ButtonInput<MouseButton>) {
    let mut down = false;
    let points: &[(f32, f64, f64)] = if targeting {
        &[(15., 30., 29.)] // first portrait while aiming
    } else {
        &[
            (7., 30., 148.),    // third portrait
            (9., 67., 528.),    // third quickbar slot
            (11., 498., 10.),   // map
            (14.5, 700., 102.), // close map
            (16., 415., 10.),   // spells / talents
        ]
    };
    for &(at, x, y) in points {
        if (at - 0.6..at + 0.65).contains(&elapsed) {
            commands.queue(move |world: &mut World| {
                world
                    .resource_mut::<crate::ui::gui::remote_hooks::GuiInput>()
                    .point(x, y);
            });
            down = (at..at + 0.25).contains(&elapsed);
        }
    }
    if down {
        buttons.press(MouseButton::Left);
    } else {
        buttons.release(MouseButton::Left);
    }
}

#[derive(Resource, Default)]
struct TargetingStills {
    placed: bool,
    targeted: bool,
    idle: bool,
    after: bool,
}

#[derive(Resource, Default)]
struct GroupStills {
    camera: bool,
    drag: bool,
    selected: bool,
}

pub(super) fn group_stills(elapsed: f32, commands: &mut Commands) {
    if (1.0..1.6).contains(&elapsed) {
        commands.queue(|world: &mut World| {
            if !std::mem::replace(&mut world.get_resource_or_init::<GroupStills>().camera, true)
                && let Some(mut camera) = world.get_resource_mut::<crate::camera::GameCamera>()
            {
                let yaw = camera.yaw();
                camera.set_view(Some(yaw + std::f32::consts::PI), None, Some(-1.));
            }
        });
    }
    let label = if (4.0..4.9).contains(&elapsed) {
        "drag"
    } else if (5.6..6.4).contains(&elapsed) {
        "group"
    } else {
        return;
    };
    commands.queue(move |world: &mut World| {
        let mut stills = world.get_resource_or_init::<GroupStills>();
        let captured = if label == "drag" {
            &mut stills.drag
        } else {
            &mut stills.selected
        };
        if std::mem::replace(captured, true) {
            return;
        }
        let Some((path, _)) = &Settings::in_world(world).startup.screenshot else {
            return;
        };
        let path = format!("{path}-{label}.png");
        world.spawn(Screenshot::primary_window()).observe(save_to_disk(path));
    });
}

pub(super) fn targeting_stills(elapsed: f32, commands: &mut Commands) {
    if (1.0..1.6).contains(&elapsed) {
        commands.queue(|world: &mut World| {
            if !std::mem::replace(&mut world.get_resource_or_init::<TargetingStills>().placed, true)
                && let Some(mut camera) = world.get_resource_mut::<crate::camera::GameCamera>()
            {
                let yaw = camera.yaw();
                camera.set_view(Some(yaw + std::f32::consts::PI), None, Some(1.));
            }
        });
    }
    if (12.0..12.6).contains(&elapsed) {
        commands.queue(|world: &mut World| {
            if std::mem::replace(&mut world.get_resource_or_init::<TargetingStills>().targeted, true) {
                return;
            }
            let slot = crate::scripting::rules::with_tables(world, |game| {
                use paragon_core::{game::combat::ability, tables::abi_base};
                let actor = paragon_core::game::party::selection::controlled(game.world.party_state());
                let bar = game.world.interface().quickbars.get(&actor)?;
                let mut selected = None;
                for (&(page, n), entry) in &bar.slots {
                    if page != bar.current || entry.is_item() || !(0..50).contains(&n) {
                        continue;
                    }
                    let mask = abi_base::target_type(game.tables, entry.ability).unwrap_or_default();
                    eprintln!("NATIVE test slot={} id={} mask={mask}", n + 1, entry.ability);
                    if mask & ability::TARGET_FRIENDLY != 0 && mask & ability::TARGET_HOSTILE == 0 {
                        selected.get_or_insert(n as u8 + 1);
                    }
                }
                selected
            });
            if let Some(slot) = slot {
                super::controls::test_slot(world, slot);
            }
        });
    }
    let label = if (5.5..6.5).contains(&elapsed) {
        "idle"
    } else if (19.8..20.8).contains(&elapsed) {
        "after"
    } else {
        return;
    };
    commands.queue(move |world: &mut World| {
        let mut stills = world.get_resource_or_init::<TargetingStills>();
        let captured = if label == "idle" {
            &mut stills.idle
        } else {
            &mut stills.after
        };
        if std::mem::replace(captured, true) {
            return;
        }
        let Some((path, _)) = &Settings::in_world(world).startup.screenshot else {
            return;
        };
        let path = format!("{path}-{label}.png");
        world.spawn(Screenshot::primary_window()).observe(save_to_disk(path));
    });
}

fn capture_aim(
    mut commands: Commands,
    settings: Res<Settings>,
    input: Option<Res<paragon_core::input::InputState>>,
    mut state: Local<(Option<Instant>, bool)>,
) {
    let Some((path, _)) = &settings.startup.screenshot else {
        return;
    };
    if state.1 {
        return;
    }
    let Some(aim) = input.as_deref().and_then(|i| i.aim.aim()) else {
        state.0 = None;
        return;
    };
    if state.0.get_or_insert_with(Instant::now).elapsed().as_secs_f32() > 0.8 {
        state.1 = true;
        eprintln!(
            "NATIVE guest cursor {} {:?} mask={}",
            aim.ability, aim.shape, aim.target_type
        );
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(format!("{path}-aim.png")));
    }
}

fn capture_book(
    mut commands: Commands,
    settings: Res<Settings>,
    tree: Res<SharedTree>,
    mut state: Local<(Screen, Option<Instant>)>,
) {
    let Some((path, _)) = &settings.startup.screenshot else {
        return;
    };
    let screen = tree.lock().top();
    if state.0 != screen {
        eprintln!("NATIVE guest screen {screen:?}");
        *state = (screen, Some(Instant::now()));
    }
    if screen != Screen::None && state.1.is_some_and(|at| at.elapsed().as_secs_f32() > 1.8) {
        state.1 = None;
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(format!("{path}-{screen:?}.png")));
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
