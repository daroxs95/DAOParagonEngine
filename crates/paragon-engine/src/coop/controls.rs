//! Native input for the companion's local copy of the game.
//!
//! Winit still receives the normal window events and the native controller orbits its
//! own game camera. Only movement, action requests and cursor picks cross the network. The guest
//! never runs the single-player input mapper. Only local screens receive menu clicks.

use bevy::input::keyboard::KeyboardInput;
use bevy::prelude::*;
use bevy::window::WindowEvent;
use paragon_coop::{AimPick, Input};
use paragon_core::game::{combat, party::selection};
use paragon_core::gui::controller::ControllerPreference;
use paragon_core::input::{bindings::held_cursor_point, tables::NumberedInput};
use paragon_core::math::Vec3 as Position;
use std::time::{Duration, Instant};

use crate::camera::GameCamera;
use crate::input::{
    InputSet, Inputs, KeyMessage, UnderCursor,
    controller::ControllerConfig,
    controls::{DragBox, Pointer},
};
use crate::scripting::rules;
use crate::vector::{ToCore, ToGlam};

const SHORTCUTS: [KeyCode; 10] = [
    KeyCode::Digit1,
    KeyCode::Digit2,
    KeyCode::Digit3,
    KeyCode::Digit4,
    KeyCode::Digit5,
    KeyCode::Digit6,
    KeyCode::Digit7,
    KeyCode::Digit8,
    KeyCode::Digit9,
    KeyCode::Digit0,
];

/// One native guest only. Other modes never install this resource.
#[derive(Resource, Default)]
pub(crate) struct GuestControls {
    pub(super) in_place: bool,
    previous_controller: Option<ControllerPreference>,
    exit: bool,
    /// Presentation only. The guest must never queue a move in its copy of the campaign.
    markers: Vec<(u32, Position)>,
    previewed: Option<Instant>,
    held: ButtonInput<KeyCode>,
    buttons: ButtonInput<MouseButton>,
    /// This frame's keys, consumed once by the network driver.
    frame: Input,
    enabled: bool,
    click: bool,
    /// Only a press that began in the world can start the native selection box.
    box_press: bool,
    box_release: Option<DragBox>,
    /// Only the host chooses to begin targeting. This window owns the cursor and mark.
    aim: Option<GuestAim>,
    #[cfg(feature = "gui")]
    pub(crate) quickbar_click: bool,
    #[cfg(feature = "gui")]
    pub(crate) clicked_slot: Option<u8>,
    #[cfg(feature = "gui")]
    clicked_companion: Option<(u8, bool)>,
    #[cfg(feature = "gui")]
    clicked_all: bool,
    #[cfg(feature = "gui")]
    click_owner: Option<u32>,
    #[cfg(feature = "gui")]
    click_force_self: bool,
    #[cfg(feature = "gui")]
    clicked_pick: Option<(u32, AimPick)>,
    test: Option<Playback>,
    playing: bool,
}

/// Read each guest member's actual formation slot without changing the host's selection.
/// WASD also uses short move orders internally, but has no fixed destination.
pub(super) fn destinations(world: &World, selected: &[u32]) -> Vec<(u32, [f32; 3])> {
    let game = rules::rules(world);
    selected
        .iter()
        .copied()
        .filter(|&id| !super::party::steering(world, id))
        .filter_map(|id| {
            let at = paragon_core::game::move_marker::get_move_to_location_target(game, id)?.to_array();
            at.iter().all(|n| n.abs() <= 1_000_000.).then_some((id, at))
        })
        .collect()
}

/// Ignore an older point still in flight immediately after a click. A rejected or lost
/// request expires on the real clock, even during tactical pause.
pub(super) fn sync_destinations(world: &mut World, state: &paragon_coop::Snapshot) {
    let controls = world.resource::<GuestControls>();
    if controls.markers.is_empty() && state.destinations.is_empty() {
        return;
    }
    if controls
        .previewed
        .is_some_and(|t| t.elapsed() < Duration::from_millis(600))
        && let Some(&(id, requested)) = controls.markers.first()
        && state.accepts_input()
        && super::replica::host_id(world, id) == state.actor
        && !state.destinations.iter().any(|&(actor, point)| {
            Some(actor) == state.actor
                && Vec3::from_array(point)
                    .truncate()
                    .distance_squared(requested.glam().truncate())
                    < 0.01
        })
    {
        return;
    }
    let mut markers = std::mem::take(&mut world.resource_mut::<GuestControls>().markers);
    markers.clear();
    for &local in rules::rules(world).party_state().selection.ids() {
        if let Some(host) = super::replica::host_id(world, local)
            && let Some(&(_, at)) = state.destinations.iter().find(|(id, _)| *id == host)
        {
            markers.push((local, Vec3::from_array(at).core()));
        }
    }
    let mut controls = world.resource_mut::<GuestControls>();
    if controls.previewed.is_some() && controls.test.as_ref().is_some_and(|t| t.join) {
        eprintln!("NATIVE join host markers={markers:?}");
    }
    controls.previewed = None;
    controls.markers = markers;
}

pub(crate) fn move_markers(world: &World) -> Option<&[(u32, Position)]> {
    world.get_resource::<GuestControls>().map(|c| c.markers.as_slice())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestAim {
    caster: u32,
    generation: u32,
    ability: i32,
}

/// Mirror BeginTargeting into the guest's own InputState. The regular cursor, glow and
/// area effect systems then draw the aim. Never execute an ability in the local copy.
pub(super) fn sync_aim(world: &mut World, actor: Option<u32>, aim: Option<(u32, i32)>) {
    let Some(controls) = world.get_resource::<GuestControls>() else {
        return;
    };
    let previous = controls.aim;
    let next = actor.zip(aim).map(|(caster, (generation, ability))| GuestAim {
        caster,
        generation,
        ability,
    });
    let current = world
        .get_resource::<paragon_core::input::InputState>()
        .and_then(|state| state.aim.aim())
        .map(|aim| (aim.caster, aim.ability));
    if previous == next && next.is_none_or(|a| Some((a.caster, a.ability)) == current) {
        return;
    }
    if previous != next && controls.test.as_ref().is_some_and(|t| t.targeting) {
        eprintln!("NATIVE guest aim {next:?}");
    }
    // A pick already in flight is bound to the exact aim that accepted the click.
    world.resource_mut::<GuestControls>().aim = next;
    if !rules::has_rules(world) {
        return;
    }
    if let Some(old) = previous
        && current == Some((old.caster, old.ability))
    {
        rules::rules_mut(world).input_mut().aim.end();
    }
    if let Some(next) = next {
        rules::with_tables(world, |game| {
            let tables = game.tables;
            let Some(mask) = paragon_core::tables::abi_base::target_type(tables, next.ability) else {
                return;
            };
            let cell = |sheet, row, column: &str| {
                tables
                    .m2da_float(sheet, column, row, "")
                    .or_else(|| tables.m2da_int(sheet, column, row, "").map(|v| v as f32))
            };
            game.world
                .ecs_mut()
                .resource_scope(|ecs, mut input: Mut<paragon_core::input::InputState>| {
                    input.aim.begin_targeting(
                        &mut ecs.resource_mut::<paragon_core::gui::Interface>(),
                        &cell,
                        next.ability,
                        next.caster,
                        paragon_core::scripting::value::OBJECT_INVALID,
                        mask,
                    );
                });
        });
    }
}

/// Use the native input context for ground hits. The host checks object eligibility
/// and applies the game's own cone reach rule after translating the guest's pick.
fn aim_pick(world: &World, under: UnderCursor) -> Option<AimPick> {
    match under {
        UnderCursor::Object(id) => Some(AimPick::Object(id)),
        UnderCursor::Ground { at, .. } if at.is_finite() => {
            let active = world.get_resource::<paragon_core::input::InputState>()?.aim.aim()?;
            paragon_core::gui::explore_targeting::aim_record_valid(
                active.target_type,
                crate::input::aim::pointed(&under),
            )
            .then_some(AimPick::Point(at.to_array()))
        }
        _ => None,
    }
}

pub(super) fn install(app: &mut App) {
    app.configure_sets(PreUpdate, InputSet::Read.run_if(not(resource_exists::<GuestControls>)))
        .add_systems(
            PreUpdate,
            capture
                .run_if(resource_exists::<GuestControls>)
                .after(bevy::input::InputSystems)
                .before(InputSet::Read)
                .before(crate::input::controller::poll_controller),
        );
}

pub(super) fn activate(world: &mut World, in_place: bool) {
    // The test is available only in the engine's opt-in screenshot-and-exit mode.
    let playback = std::env::var_os("PARAGON_SCREENSHOT").is_some()
        && std::env::var("PARAGON_COOP_TEST_INPUT").as_deref() == Ok("1");
    let previous_controller = world
        .get_resource_mut::<ControllerConfig>()
        .map(|mut controller| std::mem::replace(&mut controller.preference, ControllerPreference::Disabled));
    world.insert_resource(GuestControls {
        in_place,
        previous_controller,
        test: playback.then(|| Playback {
            join: in_place && std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("join"),
            books: std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("guest"),
            pointer: std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("pointer"),
            targeting: std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("targeting"),
            group: std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("group"),
            gear: std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("gear"),
            ..default()
        }),
        ..default()
    });
}

pub(super) fn deactivate(world: &mut World) {
    sync_aim(world, None, None);
    #[cfg(feature = "gui")]
    world.remove_resource::<super::dialogue::GuestDialogue>();
    if let Some(preference) = world
        .remove_resource::<GuestControls>()
        .and_then(|c| c.previous_controller)
        && let Some(mut controller) = world.get_resource_mut::<ControllerConfig>()
    {
        controller.preference = preference;
    }
}

/// Reproduce a short sequence on a hidden test window without controlling the user's
/// mouse or keyboard. Time advances only while the host accepts input.
#[derive(Default)]
struct Playback {
    elapsed: f32,
    join: bool,
    books: bool,
    pointer: bool,
    targeting: bool,
    group: bool,
    gear: bool,
}

impl Playback {
    fn step(&mut self, keys: &mut ButtonInput<KeyCode>, seconds: f32, aiming: bool) {
        let before = self.elapsed;
        self.elapsed += seconds.min(0.1);
        keys.reset_all();
        if self.join {
            if (2.0..4.5).contains(&self.elapsed) {
                keys.press(KeyCode::KeyW);
                if before < 2.0 {
                    eprintln!("NATIVE join walking");
                }
            }
            if before < 5.0 && self.elapsed >= 5.0 {
                keys.press(KeyCode::Escape);
                eprintln!("NATIVE join Escape");
            }
            return;
        }
        if self.group {
            if (6.0..7.5).contains(&self.elapsed) || (13.5..14.6).contains(&self.elapsed) {
                keys.press(KeyCode::KeyW);
            }
            if (16.5..17.6).contains(&self.elapsed) {
                keys.press(KeyCode::ShiftLeft);
            }
            for (at, modifier, key) in [
                (11., Some(KeyCode::ShiftLeft), KeyCode::F3),
                (13., Some(KeyCode::ControlLeft), KeyCode::KeyA),
                (15., None, KeyCode::Equal),
            ] {
                if before < at && self.elapsed >= at {
                    if let Some(modifier) = modifier {
                        keys.press(modifier);
                    }
                    keys.press(key);
                }
            }
            return;
        }
        if self.gear {
            if before < 1. && self.elapsed >= 1. {
                keys.press(KeyCode::KeyI);
            }
            return;
        }
        if self.targeting {
            for (at, key) in [
                (7., KeyCode::Digit2),
                (8., KeyCode::Space),
                (10., KeyCode::Escape),
                (11., KeyCode::Space),
                (17., KeyCode::Escape),
                (18., KeyCode::Digit7),
                (21., KeyCode::F3),
                (24., KeyCode::Slash),
            ] {
                if before < at && self.elapsed >= at && (key != KeyCode::Escape || aiming) {
                    keys.press(key);
                    eprintln!("NATIVE guest key {key:?}");
                }
            }
            return;
        }
        if self.pointer {
            for (at, key) in [
                (1., KeyCode::Digit2),
                (4., KeyCode::Digit7),
                (19., KeyCode::Escape),
                (21., KeyCode::KeyC),
                (24., KeyCode::KeyI),
                (27., KeyCode::KeyJ),
                (30., KeyCode::Escape),
            ] {
                if before < at && self.elapsed >= at {
                    keys.press(key);
                    eprintln!("NATIVE guest key {key:?}");
                }
            }
            return;
        }
        if self.books {
            for (at, key) in [
                (1., KeyCode::KeyM),
                (4.5, KeyCode::Escape),
                (6., KeyCode::KeyP),
                (9., KeyCode::Escape),
                (10.5, KeyCode::KeyK),
                (13.5, KeyCode::Escape),
                (15., KeyCode::Escape),
                (18., KeyCode::Escape),
                (19.5, KeyCode::F3),
                (21., KeyCode::Tab),
                (22.5, KeyCode::Digit1),
            ] {
                if before < at && self.elapsed >= at {
                    keys.press(key);
                    eprintln!("NATIVE guest key {key:?}");
                }
            }
            return;
        }
        if (1.0..2.5).contains(&self.elapsed) {
            keys.press(KeyCode::KeyW);
        } else if (3.0..4.2).contains(&self.elapsed) {
            keys.press(KeyCode::KeyQ);
        }
        for (at, key) in [(5.0, KeyCode::Tab), (6.0, KeyCode::KeyT), (8.5, KeyCode::Digit1)] {
            if before < at && self.elapsed >= at {
                keys.press(key);
            }
        }
    }
}

#[cfg(feature = "gui")]
pub(super) fn test_slot(world: &mut World, slot: u8) {
    if let Some(mut c) = world.get_resource_mut::<GuestControls>()
        && c.test.as_ref().is_some_and(|t| t.targeting)
    {
        c.frame.slot = Some(slot);
        c.frame.ability = true;
    }
}

impl GuestControls {
    pub(crate) fn picking_destination(&self) -> bool {
        self.click && self.aim.is_none()
    }

    #[cfg(feature = "gui")]
    pub(crate) fn menu_mouse_down(&self) -> bool {
        !self.box_press && self.buttons.pressed(MouseButton::Left)
    }

    #[cfg(feature = "gui")]
    pub(super) fn select_all_clicked(&mut self) {
        self.clicked_all = self.quickbar_click && self.aim.is_none();
    }

    /// Keep a private copy of pressed keys. The local game's buttons remain neutral
    /// so hotkeys for saves, menus, pause, party selection and console never dispatch.
    fn read<'a>(&mut self, events: impl Iterator<Item = &'a WindowEvent>, focused: bool, seconds: f32) -> f32 {
        self.held.clear();
        self.buttons.clear();
        let mut wheel = 0.0;
        let mut unfocused = !focused;
        for event in events {
            match event {
                WindowEvent::WindowCloseRequested(_) => self.exit = true,
                WindowEvent::WindowFocused(f) if !f.focused => unfocused = true,
                WindowEvent::KeyboardInput(k) if !k.repeat => {
                    if k.state.is_pressed() {
                        self.held.press(k.key_code);
                        // Keep the OS quit shortcuts available while gameplay input is blocked,
                        // including during checkpoints, menus and host pauses.
                        self.exit |= (k.key_code == KeyCode::F4 && self.force_self())
                            || (cfg!(target_os = "macos")
                                && k.key_code == KeyCode::KeyQ
                                && self.held.any_pressed([KeyCode::SuperLeft, KeyCode::SuperRight]));
                    } else {
                        self.held.release(k.key_code);
                    }
                }
                WindowEvent::MouseButtonInput(b) => {
                    if b.state.is_pressed() {
                        self.buttons.press(b.button);
                    } else {
                        self.buttons.release(b.button);
                    }
                }
                WindowEvent::MouseWheel(scroll) => wheel += scroll.y,
                _ => {}
            }
        }
        if let Some(test) = &mut self.test {
            if !test.pointer && !test.targeting && !test.group {
                self.buttons.reset_all();
            }
            let advance = self.playing || ((test.books || test.pointer || test.targeting) && test.elapsed > 0.);
            let before = test.elapsed;
            test.step(&mut self.held, if advance { seconds } else { 0.0 }, self.aim.is_some());
            if test.join && before < 0.6 && test.elapsed >= 0.6 {
                self.buttons.press(MouseButton::Right);
                self.buttons.release(MouseButton::Right);
            }
            unfocused = false;
            wheel = 0.0;
        }
        if unfocused {
            self.held.reset_all();
            self.buttons.reset_all();
        }
        self.enabled = !unfocused
            && !self.held.any_pressed([KeyCode::SuperLeft, KeyCode::SuperRight])
            && (!self.control() || (self.held.just_pressed(KeyCode::KeyA) && !self.force_self()));
        if self.enabled { wheel } else { 0.0 }
    }

    fn control(&self) -> bool {
        self.held.any_pressed([KeyCode::ControlLeft, KeyCode::ControlRight])
    }

    fn inclusive(&self) -> bool {
        self.held.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight])
    }

    /// Let the regular drag system project the party, mark creatures and draw its
    /// outline. Take the finished box before that system commits a local selection.
    fn capture_box(&mut self, drag: Option<&mut DragBox>, over_gui: bool, orbit: bool) {
        let allowed = self.playing && self.enabled && self.aim.is_none() && !self.force_self() && !orbit;
        if self.buttons.just_pressed(MouseButton::Left) {
            self.box_press = allowed && !over_gui;
        }
        if !allowed || !self.buttons.pressed(MouseButton::Left) {
            self.box_press = false;
            if let Some(drag) = drag.filter(|d| d.dragging()) {
                let finished = std::mem::take(drag);
                if allowed && self.buttons.just_released(MouseButton::Left) {
                    self.box_release = Some(finished);
                }
            }
        }
    }

    // ForceSelfTarget is the Alt modifier in the PC input table (0x10400000).
    fn force_self(&self) -> bool {
        self.held.any_pressed([KeyCode::AltLeft, KeyCode::AltRight])
    }

    fn map(&mut self, inputs: &mut Inputs, cursor: (i32, i32), dragging: bool) {
        use NumberedInput as N;

        let keys = &self.held;
        let force_self = self.force_self();
        let inclusive = self.inclusive();
        let camera = [
            (keys.pressed(KeyCode::KeyQ), N::MoveCameraLeft),
            (keys.pressed(KeyCode::KeyE), N::MoveCameraRight),
            (keys.pressed(KeyCode::ArrowUp), N::ControlCameraIncreasePitch),
            (keys.pressed(KeyCode::ArrowDown), N::ControlCameraDecreasePitch),
            (keys.pressed(KeyCode::NumpadAdd), N::ControlCameraZoomIn),
            (keys.pressed(KeyCode::Minus), N::ControlCameraZoomOut),
            (self.box_press && !inclusive, N::DragSelect),
            (self.box_press && inclusive, N::InclusiveDragSelect),
            (self.buttons.pressed(MouseButton::Right), N::CameraControlMode),
            (
                self.aim.is_some() && self.buttons.pressed(MouseButton::Left),
                N::PrePerformAbility,
            ),
        ];
        inputs.guest_camera(
            cursor,
            camera
                .into_iter()
                .filter_map(|(down, n)| (self.enabled && !force_self && down).then_some(n)),
        );
        self.click = self.enabled && !force_self && !dragging && self.buttons.just_released(MouseButton::Right);
        #[cfg(feature = "gui")]
        {
            self.quickbar_click =
                self.enabled && self.box_release.is_none() && self.buttons.just_released(MouseButton::Left);
        }
        let axis =
            |positive, negative| i8::from(keys.pressed(positive)) as f32 - i8::from(keys.pressed(negative)) as f32;
        let slot = SHORTCUTS
            .iter()
            .position(|&key| keys.just_pressed(key))
            .map(|i| (i + 1) as u8);
        let companion = [KeyCode::F1, KeyCode::F2, KeyCode::F3, KeyCode::F4]
            .iter()
            .position(|&key| keys.just_pressed(key))
            .map(|i| (i + 1) as u8);
        self.frame = if self.enabled && force_self {
            // Alt+Tab and Alt+F4 must remain OS shortcuts.
            Input {
                slot,
                ability: slot.is_some(),
                force_self: slot.is_some(),
                ..default()
            }
        } else if self.enabled && (self.control() || keys.just_pressed(KeyCode::Equal)) {
            // Ctrl+A is the only Ctrl chord enabled above. It must not also strafe.
            Input {
                toggle_all: self.aim.is_none(),
                ..default()
            }
        } else if self.enabled {
            Input {
                x: axis(KeyCode::KeyD, KeyCode::KeyA),
                y: axis(KeyCode::KeyW, KeyCode::KeyS),
                next: companion.is_none() && keys.just_pressed(KeyCode::Tab),
                companion,
                cycle_enemy: keys.just_pressed(KeyCode::KeyT),
                pause: keys.just_pressed(KeyCode::Space).then_some(true),
                ability: slot.is_some(),
                slot,
                ..default()
            }
        } else {
            Input::default()
        };
    }
}

#[derive(bevy::ecs::system::SystemParam)]
struct Devices<'w, 's> {
    events: MessageReader<'w, 's, WindowEvent>,
    keys: ResMut<'w, ButtonInput<KeyCode>>,
    buttons: ResMut<'w, ButtonInput<MouseButton>>,
    typed: ResMut<'w, Messages<KeyboardInput>>,
    pointer: Pointer<'w, 's>,
}

fn capture(
    mut controls: ResMut<GuestControls>,
    mut devices: Devices,
    mut inputs: ResMut<Inputs>,
    mut messages: MessageWriter<KeyMessage>,
    mut exit: MessageWriter<AppExit>,
    camera: Option<Res<GameCamera>>,
    mut drag: Option<ResMut<DragBox>>,
    hover: Option<Res<crate::ui::hud::PointerOverGui>>,
    time: Res<Time<Real>>,
    #[cfg(feature = "gui")] tree: Option<Res<crate::ui::gui::SharedTree>>,
    #[cfg(feature = "gui")] mut dialogue: Option<ResMut<super::dialogue::GuestDialogue>>,
    #[cfg(feature = "gui")] mut commands: Commands,
) {
    let focused = devices.pointer.focused();
    let wheel = controls.read(devices.events.read(), focused, time.delta_secs());
    if std::mem::take(&mut controls.exit) {
        exit.write(AppExit::Success);
        return;
    }
    #[cfg(feature = "gui")]
    if let Some(test) = controls.test.as_ref().filter(|test| test.pointer || test.targeting) {
        let elapsed = test.elapsed;
        if test.targeting {
            super::menu_test::targeting_stills(elapsed, &mut commands);
        }
        super::menu_test::pointer(elapsed, test.targeting, &mut commands, &mut controls.buttons);
    }
    #[cfg(feature = "gui")]
    if let Some(test) = controls.test.as_ref().filter(|test| test.group) {
        let elapsed = test.elapsed;
        super::menu_test::group_stills(elapsed, &mut commands);
        // Simulate only the guest pointer on the 960 x 540 test window.
        let (x, y) = if elapsed >= 16.4 {
            (30., 148.)
        } else if elapsed >= 8.4 {
            (30., 88.)
        } else {
            let t = f64::from((elapsed - 2.).clamp(0., 1.));
            (85. + 845. * t, 42. + 451. * t)
        };
        commands.queue(move |world: &mut World| {
            world
                .resource_mut::<crate::ui::gui::remote_hooks::GuiInput>()
                .point(x, y);
        });
        if (2.0..5.0).contains(&elapsed) || (9.0..9.25).contains(&elapsed) || (17.0..17.25).contains(&elapsed) {
            controls.buttons.press(MouseButton::Left);
        } else {
            controls.buttons.release(MouseButton::Left);
        }
    }
    // Retain window close, resize, focus, motion and the native camera's own picks.
    // Ruffle also receives raw keyboard text and mouse buttons outside the mapper.
    devices.keys.reset_all();
    devices.buttons.reset_all();
    devices.typed.clear();
    let dragging = camera.is_some_and(|c| c.cursor_held);
    let cursor = held_cursor_point(dragging, devices.pointer.physical().map(|p| (p.x, p.y)));
    #[cfg(feature = "gui")]
    if let Some(tree) = tree {
        let t = tree.lock();
        let mut menu = t.any_screen() || t.game_mode == paragon_core::gui::GameMode::Gui;
        if controls.test.as_ref().is_some_and(|p| p.books)
            && let Some(key) = controls.held.get_just_pressed().next()
        {
            eprintln!(
                "NATIVE routing {key:?} enabled={} front={} loading={} mode={:?} top={:?} dragging={dragging}",
                controls.enabled,
                t.front_end,
                t.loading_up,
                t.game_mode,
                t.top()
            );
        }
        if controls.enabled && t.front_end == 2 && !t.loading_up && !dragging {
            if !menu && let Some(ref mut view) = dialogue {
                view.keys(&controls.held);
            }
            let cancel = !menu && controls.aim.is_some() && controls.held.just_pressed(KeyCode::Escape);
            if !cancel
                && !controls.force_self()
                && let Some(action) = super::menus::hotkey(&controls.held, t.top())
            {
                messages.write(action);
                menu = true;
            }
            if !controls.force_self() && controls.buttons.just_pressed(MouseButton::Left) {
                messages.write(KeyMessage::Other("GUICursorLeftButtonDownMessage"));
            }
            if !controls.force_self() && controls.buttons.just_released(MouseButton::Left) {
                messages.write(KeyMessage::Other("GUICursorLeftButtonUpMessage"));
            }
            if menu && wheel != 0. {
                messages.write(KeyMessage::Other(if wheel > 0. {
                    "GUICursorScrollUpMessage"
                } else {
                    "GUICursorScrollDownMessage"
                }));
            }
        }
        if menu {
            controls.enabled = false;
        }
    }
    let over_gui = hover.is_some_and(|gui| gui.over || gui.targeted_player.is_some());
    controls.capture_box(drag.as_deref_mut(), over_gui, dragging);
    controls.map(&mut inputs, cursor, dragging);
    if controls.enabled && wheel > 0.0 {
        messages.write(KeyMessage::CameraZoomIn);
    } else if controls.enabled && wheel < 0.0 {
        messages.write(KeyMessage::CameraZoomOut);
    }
}

#[derive(Clone, Copy)]
struct Actor {
    id: u32,
}

fn selected(world: &World) -> Option<Actor> {
    if !rules::has_rules(world) {
        return None;
    }
    let game = rules::rules(world);
    let id = selection::controlled(game.party_state());
    let feet = game.place(id)?.position.glam().truncate();
    feet.is_finite().then_some(Actor { id })
}

/// The GUI has now resolved the topmost movie for this release. A portrait used to
/// aim is a target, never a switch request. No click passes through a menu or HUD.
#[cfg(feature = "gui")]
pub(crate) fn record_click(world: &mut World, slot: Option<u8>, portraits: bool) {
    let active = world.get_resource::<GuestControls>().and_then(|c| c.aim);
    let hover = world.get_resource::<crate::ui::hud::PointerOverGui>();
    let portrait = hover
        .filter(|_| portraits && slot.is_none() && rules::has_rules(world))
        .and_then(|gui| gui.targeted_player)
        .filter(|&id| {
            paragon_core::game::party::party_bar::party_bar(rules::rules(world))
                .members
                .contains(&id)
        });
    let picked = active.filter(|_| slot.is_none()).and_then(|aim| {
        let target = if portraits {
            AimPick::Object(portrait?)
        } else if hover.is_some_and(|gui| gui.over || gui.targeted_player.is_some()) {
            return None;
        } else {
            aim_pick(world, *world.get_resource::<UnderCursor>()?)?
        };
        Some((aim.generation, target))
    });
    let clicked_member = portrait.or_else(|| {
        if portraits
            || slot.is_some()
            || !rules::has_rules(world)
            || hover.is_some_and(|gui| gui.over || gui.targeted_player.is_some())
        {
            return None;
        }
        world.get_resource::<UnderCursor>()?.object()
    });
    let switch = clicked_member.filter(|_| active.is_none()).and_then(|id| {
        paragon_core::game::party::party_bar::party_bar(rules::rules(world))
            .members
            .iter()
            .position(|&member| member == id)
            .map(|i| (i + 1) as u8)
    });
    if let Some(mut guest) = world.get_resource_mut::<GuestControls>() {
        guest.clicked_slot = slot;
        guest.clicked_companion = switch.map(|index| (index, guest.inclusive()));
        guest.clicked_pick = picked;
    }
}

/// Network slots follow the portrait bar. The host checks availability again.
fn group_mask(world: &World, drag: &DragBox) -> Option<u8> {
    let game = rules::rules(world);
    let members = paragon_core::game::party::party_bar::party_bar(game).members;
    let ids = drag.inside();
    let mask = members.iter().take(4).enumerate().fold(
        0u8,
        |mask, (i, id)| {
            if ids.contains(id) { mask | (1 << i) } else { mask }
        },
    );
    (mask != 0).then_some(mask)
}

/// Called once each frame by the guest transport. The local camera's heading uses
/// the same +X toward +Y game coordinates as the authoritative host's steering.
pub(super) fn sample(world: &mut World, can_act: bool) -> Input {
    let yaw = world.get_resource::<GameCamera>().map_or(0.0, GameCamera::heading);
    let actor = if can_act { selected(world) } else { None };
    let pick = world.get_resource::<UnderCursor>().copied().unwrap_or_default();
    #[cfg(not(feature = "gui"))]
    let world_pick = aim_pick(world, pick);
    let over_gui = world
        .get_resource::<crate::ui::hud::PointerOverGui>()
        .is_some_and(|gui| gui.over);
    #[cfg(feature = "gui")]
    let (pick, over_gui) = if let Some(actor) = actor
        && world.resource::<GuestControls>().click
        && world.resource::<GuestControls>().test.as_ref().is_some_and(|t| t.join)
    {
        (super::menu_test::join_ground(world, actor.id), false)
    } else {
        (pick, over_gui)
    };
    let hostile = match (actor, pick) {
        (Some(actor), UnderCursor::Object(target)) if world.resource::<GuestControls>().click => {
            !rules::rules(world).creature_dead(target) && combat::hostile_to(rules::rules(world), target, actor.id)
        }
        _ => false,
    };
    let mut controls = world.resource_mut::<GuestControls>();
    let controls = &mut *controls;
    let mut input = std::mem::take(&mut controls.frame);
    let click = std::mem::take(&mut controls.click);
    let drag = controls.box_release.take();
    let mut toggle = input.companion.filter(|_| controls.inclusive());
    controls.playing = can_act && controls.enabled && yaw.is_finite() && actor.is_some();
    let aim = controls.aim.filter(|a| Some(a.caster) == actor.map(|a| a.id));
    #[cfg(feature = "gui")]
    {
        let clicked = controls.clicked_slot.take();
        let portrait = controls.clicked_companion.take();
        let all = std::mem::take(&mut controls.clicked_all);
        let picked = controls.clicked_pick.take();
        if controls.playing && controls.click_owner == actor.map(|a| a.id) {
            if all && aim.is_none() {
                input.toggle_all = true;
            } else if let Some((index, inclusive)) = portrait.filter(|_| aim.is_none()) {
                input.companion = Some(index);
                toggle = inclusive.then_some(index);
                input.next = false;
            } else if clicked.is_some() {
                input.slot = clicked;
                input.ability = true;
                input.force_self = controls.click_force_self;
            } else if let Some((generation, target)) = picked
                && aim.is_some_and(|aim| aim.generation == generation)
            {
                input.pick = Some((generation, target));
            }
        }
        controls.quickbar_click &= controls.playing;
        controls.click_owner = actor.filter(|_| controls.quickbar_click).map(|a| a.id);
        controls.click_force_self = controls.force_self();
    }
    if !controls.playing {
        if !can_act {
            controls.markers.clear();
            controls.previewed = None;
        }
        return Input::default();
    }
    input.yaw = yaw;
    if let Some(active) = aim {
        if click || controls.held.just_pressed(KeyCode::Escape) {
            input.pick = Some((active.generation, AimPick::Cancel));
        }
        #[cfg(not(feature = "gui"))]
        if !over_gui && controls.buttons.just_released(MouseButton::Left) {
            input.pick = world_pick.map(|target| (active.generation, target));
        }
    } else if click && !over_gui && !input.ability {
        input.walk = match pick {
            UnderCursor::Ground { at, can_move: true, .. } if at.is_finite() => Some(at.to_array()),
            _ => None,
        };
        if hostile {
            input.attack = true;
            input.attack_target = pick.object();
        } else if !input.ability {
            input.interact = pick.object();
        }
    }
    // At most one action can leave a frame. Never combine a cancel, a click and
    // a quickbar key into an ambiguous request.
    if input.pick.is_some() {
        if controls.test.as_ref().is_some_and(|t| t.targeting) {
            eprintln!("NATIVE guest aim click {:?}", input.pick);
        }
        return Input {
            yaw,
            pick: input.pick,
            pause: input.pause,
            ..default()
        };
    }
    if input.toggle_all || drag.is_some() || toggle.is_some() {
        if aim.is_some() {
            return Input::default();
        }
        if input.toggle_all {
            return Input {
                yaw,
                toggle_all: true,
                ..default()
            };
        }
        if let Some(drag) = drag {
            let inclusive = controls.inclusive();
            let selection = group_mask(world, &drag);
            if world.resource::<GuestControls>().test.as_ref().is_some_and(|t| t.group) {
                eprintln!("NATIVE guest box slots={selection:?} inside={:?}", drag.inside());
            }
            return Input {
                yaw,
                selection,
                inclusive: inclusive && selection.is_some(),
                ..default()
            };
        }
        // The host applies each modifier to its current selection, including clicks
        // that are still in flight when the next portrait is pressed.
        return Input {
            yaw,
            companion: toggle,
            inclusive: true,
            ..default()
        };
    }
    if input.ability {
        input.attack = false;
        input.attack_target = None;
    } else if controls.held.just_pressed(KeyCode::Slash) && !controls.force_self() {
        return Input {
            gear: Some(paragon_coop::GearAction::SwapWeapons),
            ..Default::default()
        };
    }
    if let Some(at) = input.walk
        && let Some(actor) = actor
        && !input.changes_party()
    {
        // Show the lead's ring on the release frame, before the network round trip.
        controls.markers.clear();
        controls.markers.push((actor.id, Vec3::from_array(at).core()));
        controls.previewed = Some(Instant::now());
        if controls.test.as_ref().is_some_and(|t| t.join) {
            eprintln!("NATIVE join preview markers={:?}", controls.markers);
        }
    }
    input
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::input::ButtonState;
    use bevy::input::keyboard::{Key, NativeKey};
    use paragon_core::game::{combat::HEALTH, party::membership};
    use paragon_core::math::Vec3 as Position;
    use paragon_core::world::{World as Rules, properties::PropertyValue, state::object::ObjectType};

    fn key(code: KeyCode) -> KeyboardInput {
        KeyboardInput {
            key_code: code,
            logical_key: Key::Unidentified(NativeKey::Unidentified),
            state: ButtonState::Pressed,
            text: None,
            repeat: false,
            window: Entity::PLACEHOLDER,
        }
    }

    #[test]
    fn guest_capture_keeps_camera_input_but_does_not_dispatch_local_actions() {
        let mut app = App::new();
        crate::input::bindings::test_bindings(&mut app);
        app.add_message::<KeyboardInput>();
        install(&mut app);
        let w = app.world_mut();
        activate(w, false);
        w.resource_mut::<GuestControls>().test = None;
        w.spawn((
            Window {
                focused: true,
                ..default()
            },
            bevy::window::PrimaryWindow,
        ));
        for code in [
            KeyCode::KeyW,
            KeyCode::KeyQ,
            KeyCode::Space,
            KeyCode::F5,
            KeyCode::Escape,
        ] {
            w.resource_mut::<ButtonInput<KeyCode>>().press(code);
            w.write_message(key(code));
            w.write_message(WindowEvent::KeyboardInput(key(code)));
        }
        app.update();
        let w = app.world();
        let controls = w.resource::<GuestControls>();
        assert_eq!(controls.frame.y, 1.0);
        assert_eq!(controls.frame.pause, Some(true));
        assert!(!controls.frame.attack);
        assert!(w.resource::<Inputs>().is_down(NumberedInput::MoveCameraLeft));
        assert!(!w.resource::<Inputs>().is_down(NumberedInput::MoveCharacterForward));
        assert!(w.resource::<Messages<KeyMessage>>().is_empty());
        assert!(w.resource::<Messages<KeyboardInput>>().is_empty());
        assert!(w.resource::<ButtonInput<KeyCode>>().get_pressed().next().is_none());
    }

    #[test]
    fn window_close_and_quit_shortcut_work_before_gameplay_starts() {
        for close in [true, false] {
            let mut app = App::new();
            crate::input::bindings::test_bindings(&mut app);
            app.add_message::<KeyboardInput>().init_resource::<ControllerConfig>();
            install(&mut app);
            let w = app.world_mut();
            activate(w, true);
            assert_eq!(
                w.resource::<ControllerConfig>().preference,
                ControllerPreference::Disabled
            );
            let window = w.spawn((Window::default(), bevy::window::PrimaryWindow)).id();
            if close {
                w.write_message(WindowEvent::WindowCloseRequested(bevy::window::WindowCloseRequested {
                    window,
                }));
            } else {
                for code in [KeyCode::AltLeft, KeyCode::F4] {
                    w.write_message(WindowEvent::KeyboardInput(key(code)));
                }
            }
            app.update();
            assert_eq!(app.should_exit(), Some(AppExit::Success));
            deactivate(app.world_mut());
            assert!(!app.world().contains_resource::<GuestControls>());
            assert_eq!(
                app.world().resource::<ControllerConfig>().preference,
                ControllerPreference::Auto
            );
        }
    }

    #[test]
    fn hotkeys_are_edges_and_focus_loss_clears_held_movement() {
        let mut controls = GuestControls::default();
        let mut inputs = Inputs::default();
        let keys = [KeyCode::KeyD, KeyCode::Tab, KeyCode::KeyT, KeyCode::Digit0]
            .map(|code| WindowEvent::KeyboardInput(key(code)));
        controls.read(keys.iter(), true, 0.1);
        controls.map(&mut inputs, (100, 200), false);
        assert_eq!(controls.frame.slot, Some(10));
        assert!(controls.frame.next && controls.frame.cycle_enemy && controls.frame.ability);
        controls.read(std::iter::empty(), true, 0.1);
        controls.map(&mut inputs, (100, 200), false);
        assert_eq!(controls.frame.slot, None);
        assert!(!controls.frame.next && !controls.frame.cycle_enemy && !controls.frame.ability);
        assert_eq!(controls.frame.x, 1.0);
        controls.read(std::iter::empty(), false, 0.1);
        controls.read(std::iter::empty(), true, 0.1);
        controls.map(&mut inputs, (100, 200), false);
        assert_eq!(controls.frame.x, 0.0);
    }

    #[test]
    fn function_keys_request_party_slots_once_and_override_tab() {
        let mut controls = GuestControls::default();
        let mut inputs = Inputs::default();
        for (i, code) in [KeyCode::F1, KeyCode::F2, KeyCode::F3, KeyCode::F4]
            .into_iter()
            .enumerate()
        {
            let keys = [code, KeyCode::Tab].map(|keycode| WindowEvent::KeyboardInput(key(keycode)));
            controls.read(keys.iter(), true, 0.1);
            controls.map(&mut inputs, (100, 200), false);
            assert_eq!(controls.frame.companion, Some(i as u8 + 1));
            assert!(!controls.frame.next);
            controls.read(std::iter::empty(), true, 0.1);
            controls.map(&mut inputs, (100, 200), false);
            assert_eq!(controls.frame.companion, None);
            controls.held.reset_all();
        }
    }

    fn press(w: &mut Rules, codes: &[KeyCode]) -> Input {
        let mut controls = w.ecs_mut().resource_mut::<GuestControls>();
        controls.held.reset_all();
        let events: Vec<_> = codes
            .iter()
            .map(|&code| WindowEvent::KeyboardInput(key(code)))
            .collect();
        controls.read(events.iter(), true, 0.1);
        controls.map(&mut Inputs::default(), (10, 10), false);
        sample(w.ecs_mut(), true)
    }

    #[test]
    fn shift_party_keys_send_independent_toggles_without_mutating_the_replica() {
        let (mut w, id) = party();
        let hero = w.hero();
        let input = press(&mut w, &[KeyCode::ShiftLeft, KeyCode::F2, KeyCode::Tab]);
        assert_eq!(input.companion, Some(2));
        assert!(!input.next && input.inclusive);
        assert_eq!(w.party_state().selection.ids(), &[hero]);
        assert!(!sample(w.ecs_mut(), true).changes_party());
        assert!(press(&mut w, &[KeyCode::ShiftLeft, KeyCode::F1]).inclusive);
        selection::set_selection_list(&mut w, &[id, hero], true);
        assert!(press(&mut w, &[KeyCode::ShiftRight, KeyCode::F2]).inclusive);
        assert_eq!(press(&mut w, &[KeyCode::F2]).companion, Some(2));
    }

    #[test]
    fn select_all_chords_send_one_toggle_without_movement_or_leaking_other_shortcuts() {
        let (mut w, id) = party();
        for chord in [&[KeyCode::Equal][..], &[KeyCode::ControlLeft, KeyCode::KeyA]] {
            let input = press(&mut w, chord);
            assert!(input.toggle_all);
            assert_eq!(input.direction(), [0., 0.]);
            assert!(!sample(w.ecs_mut(), true).changes_party());
        }
        assert!(!press(&mut w, &[KeyCode::ControlRight, KeyCode::F2]).changes_party());
        assert!(!press(&mut w, &[KeyCode::SuperLeft, KeyCode::KeyA]).changes_party());
        aim_fixture(&mut w, id);
        assert!(!press(&mut w, &[KeyCode::Equal]).changes_party());
        assert!(!press(&mut w, &[KeyCode::ShiftLeft, KeyCode::F1]).changes_party());
    }

    #[test]
    fn only_a_world_press_can_start_dragging_and_shift_extends_the_native_box() {
        let mut controls = GuestControls {
            playing: true,
            enabled: true,
            ..default()
        };
        let mut inputs = Inputs::default();
        controls.buttons.press(MouseButton::Left);
        controls.capture_box(None, true, false);
        controls.buttons.clear();
        controls.capture_box(None, false, false);
        controls.map(&mut inputs, (100, 100), false);
        assert!(!inputs.is_down(NumberedInput::DragSelect));
        controls.buttons.reset_all();
        controls.buttons.press(MouseButton::Left);
        controls.capture_box(None, false, false);
        controls.map(&mut inputs, (100, 100), false);
        assert!(inputs.is_down(NumberedInput::DragSelect));
        controls.held.press(KeyCode::ShiftRight);
        controls.map(&mut inputs, (150, 150), false);
        assert!(inputs.is_down(NumberedInput::InclusiveDragSelect));
        assert!(!inputs.is_down(NumberedInput::DragSelect));
        controls.read(std::iter::empty(), false, 0.1);
        controls.capture_box(None, false, false);
        assert!(!controls.box_press);
        controls.enabled = true;
        controls.aim = Some(GuestAim {
            caster: 1,
            generation: 1,
            ability: 5,
        });
        controls.buttons.press(MouseButton::Left);
        controls.capture_box(None, false, false);
        controls.map(&mut inputs, (175, 175), false);
        assert!(!inputs.is_down(NumberedInput::DragSelect));
        assert!(inputs.is_down(NumberedInput::PrePerformAbility));
    }

    #[test]
    fn right_click_moves_to_the_actual_point_once_even_during_tactical_pause() {
        let (mut w, id) = party();
        selection::set_selection_list(&mut w, &[id], true);
        w.set_paused(true, true);
        let at = Vec3::new(1., 35., 2.);
        w.ecs_mut().insert_resource(UnderCursor::Ground {
            at,
            walkable: true,
            can_move: true,
        });
        w.ecs_mut().resource_mut::<GuestControls>().click = true;
        let command = sample(w.ecs_mut(), true);
        assert_eq!(command.walk, Some(at.to_array()));
        assert_eq!(command.direction(), [0., 0.]);
        assert_eq!(move_markers(w.ecs()).unwrap(), &[(id, at.core())]);
        assert_eq!(
            paragon_core::game::move_marker::get_move_to_location_target(&w, id),
            None
        );
        assert!(sample(w.ecs_mut(), true).walk.is_none());
    }

    #[test]
    fn guest_markers_follow_the_hosts_orders_and_clear_when_they_end() {
        use paragon_core::game::commands::{CommandData, FLAG_PLAYER, MOVE_TO_LOCATION};
        let (mut host, id) = party();
        let (mut guest, local) = party();
        let clicked = Position::new(1., 5., 0.);
        let mut order = CommandData {
            kind: MOVE_TO_LOCATION,
            vectors: vec![clicked],
            ..default()
        };
        order.set_flag(FLAG_PLAYER, true);
        host.orders_mut(id).unwrap().commands.push_back(order);
        let mut frame = super::super::replica::capture(host.ecs(), Some(id), false).unwrap();
        frame.destinations = destinations(host.ecs(), &[id]);
        assert_eq!(frame.destinations, [(id, clicked.to_array())]);
        assert_eq!(host.party_state().selection.ids(), &[host.hero()]);
        // A guest save may use a different local ID for the same companion.
        let other_id = id + 123;
        frame.units.iter_mut().find(|u| u.id == id).unwrap().id = other_id;
        frame.actor = Some(other_id);
        frame.destinations[0].0 = other_id;
        assert_eq!(
            super::super::replica::apply_frame(guest.ecs_mut(), &std::sync::Arc::new(frame.clone())),
            Ok(Some(local))
        );
        sync_destinations(guest.ecs_mut(), &frame);
        assert_eq!(move_markers(guest.ecs()).unwrap(), &[(local, clicked)]);
        frame.destinations.clear();
        sync_destinations(guest.ecs_mut(), &frame);
        assert!(move_markers(guest.ecs()).unwrap().is_empty());
        // An older frame cannot erase the immediate preview. A rejected click must eventually clear.
        guest.ecs_mut().insert_resource(UnderCursor::Ground {
            at: clicked.glam(),
            walkable: true,
            can_move: true,
        });
        guest.ecs_mut().resource_mut::<GuestControls>().click = true;
        assert!(sample(guest.ecs_mut(), true).walk.is_some());
        sync_destinations(guest.ecs_mut(), &frame);
        assert_eq!(move_markers(guest.ecs()).unwrap(), &[(local, clicked)]);
        guest.ecs_mut().resource_mut::<GuestControls>().previewed = Some(Instant::now() - Duration::from_secs(2));
        sync_destinations(guest.ecs_mut(), &frame);
        assert!(move_markers(guest.ecs()).unwrap().is_empty());
    }

    fn party() -> (Rules, u32) {
        let mut w = Rules::default();
        let area = w.add(ObjectType::Area, "area", "", w.module(), Position::ZERO);
        let hero = w.hero();
        w.put_in_area(hero, area);
        w.store_property(hero, HEALTH, PropertyValue::Current, 20.0);
        let id = w.add(ObjectType::Creature, "companion", "", area, Position::ZERO);
        w.store_property(id, HEALTH, PropertyValue::Current, 15.0);
        membership::set_follower_state(&mut w, id, membership::ACTIVE);
        selection::set_selection_list(&mut w, &[hero], true);
        w.ecs_mut().init_resource::<Time<Real>>();
        w.ecs_mut().insert_resource(GuestControls {
            enabled: true,
            ..default()
        });
        (w, id)
    }

    #[test]
    fn space_requests_one_pause_per_press_without_an_attack_or_cancel() {
        let (mut w, id) = party();
        aim_fixture(&mut w, id);
        let mut inputs = Inputs::default();
        let keys = [WindowEvent::KeyboardInput(key(KeyCode::Space))];
        for (events, expected) in [(keys.as_slice(), Some(true)), (&[][..], None)] {
            let mut controls = w.ecs_mut().resource_mut::<GuestControls>();
            controls.read(events.iter(), true, 0.1);
            controls.map(&mut inputs, (100, 200), false);
            let input = sample(w.ecs_mut(), true);
            assert_eq!(input.pause, expected);
            assert!(input.pick.is_none() && !input.attack && !input.ability);
            assert!(w.input().aim.is_in_targeting_mode());
        }
    }

    #[test]
    fn force_self_is_alt_without_repurposing_window_shortcuts_or_sending_two_actions() {
        let (mut w, id) = party();
        selection::set_selection_list(&mut w, &[id], true);
        let mut inputs = Inputs::default();
        let mut controls = w.ecs_mut().resource_mut::<GuestControls>();
        let keys = [
            KeyCode::AltLeft,
            KeyCode::Digit5,
            KeyCode::Tab,
            KeyCode::F4,
            KeyCode::Space,
        ]
        .map(|code| WindowEvent::KeyboardInput(key(code)));
        controls.read(keys.iter(), true, 0.1);
        controls.map(&mut inputs, (100, 200), false);
        let input = sample(w.ecs_mut(), true);
        assert!(input.force_self && input.ability && !input.next && !input.attack);
        assert_eq!(input.companion, None);
        assert_eq!(input.slot, Some(5));
        w.ecs_mut().resource_mut::<GuestControls>().frame = Input {
            attack: true,
            ability: true,
            slot: Some(5),
            ..default()
        };
        let input = sample(w.ecs_mut(), true);
        assert!(!input.attack && input.ability);
    }

    fn aim_fixture(w: &mut Rules, id: u32) {
        selection::set_selection_list(w, &[id], true);
        w.ecs_mut().resource_mut::<GuestControls>().aim = Some(GuestAim {
            caster: id,
            generation: 9,
            ability: 5,
        });
        w.input_mut().aim.begin_targeting(
            &mut paragon_core::gui::Interface::default(),
            &|_, _, _| None,
            5,
            id,
            paragon_core::scripting::value::OBJECT_INVALID,
            paragon_core::game::combat::ability::TARGET_GROUND,
        );
    }

    #[test]
    fn right_click_and_escape_cancel_targeting_before_steering_or_attacking() {
        let (mut w, id) = party();
        aim_fixture(&mut w, id);
        let generation = w.input().aim.aim().unwrap().generation;
        sync_aim(w.ecs_mut(), Some(id), Some((9, 5)));
        assert_eq!(w.input().aim.aim().unwrap().generation, generation);
        for right in [true, false] {
            let mut controls = w.ecs_mut().resource_mut::<GuestControls>();
            controls.click = right;
            if !right {
                controls.held.press(KeyCode::Escape);
            }
            controls.frame.attack = true;
            let input = sample(w.ecs_mut(), true);
            assert_eq!(input.pick, Some((9, AimPick::Cancel)));
            assert!(!input.attack && !input.ability && input.companion.is_none());
        }
        sync_aim(w.ecs_mut(), None, None);
        assert!(!w.input().aim.is_in_targeting_mode());
        assert_eq!(sample(w.ecs_mut(), true).pick, None);
    }

    #[cfg(feature = "gui")]
    #[test]
    fn aiming_uses_the_portrait_or_world_hit_once_and_never_switches_or_clicks_through() {
        let (mut w, id) = party();
        let hero = w.hero();
        aim_fixture(&mut w, id);
        let release = |w: &mut Rules, portrait, over, pick| {
            w.ecs_mut().insert_resource(crate::ui::hud::PointerOverGui {
                targeted_player: portrait,
                over,
                ..default()
            });
            w.ecs_mut().insert_resource::<UnderCursor>(pick);
            w.ecs_mut().resource_mut::<GuestControls>().quickbar_click = true;
            sample(w.ecs_mut(), true);
            record_click(w.ecs_mut(), None, portrait.is_some());
            w.ecs_mut().resource_mut::<GuestControls>().quickbar_click = false;
        };
        let ground = UnderCursor::Ground {
            at: Vec3::X,
            walkable: true,
            can_move: false,
        };
        release(&mut w, Some(hero), true, ground);
        let input = sample(w.ecs_mut(), true);
        assert_eq!(input.pick, Some((9, AimPick::Object(hero))));
        assert_eq!(input.companion, None);
        assert_eq!(sample(w.ecs_mut(), true).pick, None);
        release(&mut w, None, true, ground);
        assert_eq!(sample(w.ecs_mut(), true).pick, None);
        release(&mut w, None, false, ground);
        assert_eq!(sample(w.ecs_mut(), true).pick, Some((9, AimPick::Point([1., 0., 0.]))));
        release(&mut w, None, false, UnderCursor::Object(id));
        assert_eq!(sample(w.ecs_mut(), true).pick, Some((9, AimPick::Object(id))));
        release(&mut w, Some(hero), true, ground);
        w.ecs_mut()
            .resource_mut::<GuestControls>()
            .aim
            .as_mut()
            .unwrap()
            .generation += 1;
        assert_eq!(sample(w.ecs_mut(), true).pick, None);
    }

    #[test]
    fn sampling_requires_control_and_does_not_replay_a_tap_after_pause() {
        let (mut w, id) = party();
        w.ecs_mut().resource_mut::<GuestControls>().frame.attack = true;
        assert!(!sample(w.ecs_mut(), false).attack);
        selection::set_selection(&mut w, id, false);
        w.ecs_mut().resource_mut::<GuestControls>().frame.attack = true;
        assert!(!sample(w.ecs_mut(), false).attack);
        assert!(!sample(w.ecs_mut(), true).attack);
        w.ecs_mut().resource_mut::<GuestControls>().frame.attack = true;
        assert!(sample(w.ecs_mut(), true).attack);
        assert!(!sample(w.ecs_mut(), true).attack);
    }

    #[cfg(feature = "gui")]
    #[test]
    fn only_a_foreground_portrait_rollover_requests_a_party_slot() {
        let (mut w, id) = party();
        selection::set_selection_list(&mut w, &[id], true);
        w.ecs_mut().insert_resource(crate::ui::hud::PointerOverGui {
            targeted_player: Some(id),
            ..default()
        });
        for front in [true, false] {
            w.ecs_mut().resource_mut::<GuestControls>().quickbar_click = true;
            sample(w.ecs_mut(), true);
            record_click(w.ecs_mut(), None, front);
            w.ecs_mut().resource_mut::<GuestControls>().quickbar_click = false;
            let input = sample(w.ecs_mut(), true);
            assert_eq!(input.companion, front.then_some(2));
            assert!(!input.next && !input.ability);
            assert_eq!(sample(w.ecs_mut(), true).companion, None);
        }
    }

    #[cfg(feature = "gui")]
    #[test]
    fn shift_click_reads_the_modifier_at_release_for_world_and_portrait_and_the_party_button_is_remote() {
        let (mut w, id) = party();
        for portrait in [false, true] {
            w.ecs_mut().insert_resource(crate::ui::hud::PointerOverGui {
                targeted_player: portrait.then_some(id),
                over: portrait,
                ..default()
            });
            w.ecs_mut().insert_resource(UnderCursor::Object(id));
            let mut controls = w.ecs_mut().resource_mut::<GuestControls>();
            controls.quickbar_click = true;
            controls.held.press(KeyCode::ShiftLeft);
            sample(w.ecs_mut(), true);
            record_click(w.ecs_mut(), None, portrait);
            let mut controls = w.ecs_mut().resource_mut::<GuestControls>();
            controls.quickbar_click = false;
            controls.held.reset_all();
            let input = sample(w.ecs_mut(), true);
            assert_eq!(input.companion, Some(2));
            assert!(input.inclusive);
        }
        w.ecs_mut().resource_mut::<GuestControls>().quickbar_click = true;
        sample(w.ecs_mut(), true);
        let tree = crate::ui::gui::SharedTree::default();
        assert!(super::super::menus::consume(
            &mut w,
            &tree,
            "Party.ToggleFullPartySelectMessage"
        ));
        w.ecs_mut().resource_mut::<GuestControls>().quickbar_click = false;
        assert!(sample(w.ecs_mut(), true).toggle_all);
        assert!(!sample(w.ecs_mut(), true).toggle_all);
        assert_eq!(w.party_state().selection.ids(), &[w.hero()]);
    }

    #[cfg(feature = "gui")]
    #[test]
    fn a_world_click_selects_only_party_members_and_never_through_the_hud() {
        let (mut w, id) = party();
        for (target, over, expected) in [(id, false, Some(2)), (id, true, None), (w.module(), false, None)] {
            w.ecs_mut()
                .insert_resource(crate::ui::hud::PointerOverGui { over, ..default() });
            w.ecs_mut().insert_resource(UnderCursor::Object(target));
            w.ecs_mut().resource_mut::<GuestControls>().quickbar_click = true;
            sample(w.ecs_mut(), true);
            record_click(w.ecs_mut(), None, false);
            w.ecs_mut().resource_mut::<GuestControls>().quickbar_click = false;
            assert_eq!(sample(w.ecs_mut(), true).companion, expected);
        }
    }

    #[cfg(feature = "gui")]
    #[test]
    fn quickbar_click_is_for_the_selected_companion_only_and_consumed_once() {
        let (mut w, id) = party();
        let area = w.place(id).unwrap().area;
        let other = w.add(ObjectType::Creature, "other", "", area, Position::ZERO);
        w.store_property(other, HEALTH, PropertyValue::Current, 15.0);
        membership::set_follower_state(&mut w, other, membership::ACTIVE);
        selection::set_selection_list(&mut w, &[id], true);
        for owner in [id, other] {
            w.ecs_mut().resource_mut::<GuestControls>().quickbar_click = true;
            sample(w.ecs_mut(), true);
            let mut controls = w.ecs_mut().resource_mut::<GuestControls>();
            assert_eq!(controls.click_owner, Some(id));
            controls.quickbar_click = false;
            controls.clicked_slot = Some(3);
            selection::set_selection_list(&mut w, &[owner], true);
            let action = sample(w.ecs_mut(), true);
            assert_eq!(action.ability, owner == id);
            assert_eq!(action.slot, (owner == id).then_some(3));
            selection::set_selection_list(&mut w, &[id], true);
            assert!(!sample(w.ecs_mut(), true).ability);
        }
    }
}
