//! Native input for the companion's local copy of the game.
//!
//! Winit still receives the normal window events and the native controller orbits its
//! own game camera. Only bounded, camera-relative orders cross the network. The guest
//! never runs the single-player input mapper. Only local screens receive menu clicks.

use std::time::Duration;

use bevy::input::keyboard::KeyboardInput;
use bevy::prelude::*;
use bevy::window::WindowEvent;
use paragon_coop::Input;
use paragon_core::game::{combat, party::selection};
use paragon_core::gui::controller::ControllerPreference;
use paragon_core::input::{bindings::held_cursor_point, tables::NumberedInput};

use crate::camera::GameCamera;
use crate::input::{InputSet, Inputs, KeyMessage, UnderCursor, controller::ControllerConfig, controls::Pointer};
use crate::scripting::rules;
use crate::vector::ToGlam;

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
    held: ButtonInput<KeyCode>,
    buttons: ButtonInput<MouseButton>,
    /// This frame's keys, consumed once by the network driver.
    frame: Input,
    enabled: bool,
    destination: Option<Walk>,
    click: bool,
    #[cfg(feature = "gui")]
    pub(crate) quickbar_click: bool,
    #[cfg(feature = "gui")]
    pub(crate) clicked_slot: Option<u8>,
    #[cfg(feature = "gui")]
    clicked_companion: Option<u8>,
    #[cfg(feature = "gui")]
    click_owner: Option<u32>,
    test: Option<Playback>,
    playing: bool,
}

pub(super) fn install(app: &mut App) {
    // The test is available only in the engine's opt-in screenshot-and-exit mode.
    let playback = std::env::var_os("PARAGON_SCREENSHOT").is_some()
        && std::env::var("PARAGON_COOP_TEST_INPUT").as_deref() == Ok("1");
    if let Some(mut controller) = app.world_mut().get_resource_mut::<ControllerConfig>() {
        controller.preference = ControllerPreference::Disabled;
    }
    app.insert_resource(GuestControls {
        test: playback.then(|| Playback {
            books: std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("guest"),
            pointer: std::env::var("PARAGON_COOP_TEST_MENU").as_deref() == Ok("pointer"),
            ..default()
        }),
        ..default()
    })
    .configure_sets(PreUpdate, InputSet::Read.run_if(|| false))
    .add_systems(
        PreUpdate,
        capture
            .after(bevy::input::InputSystems)
            .before(InputSet::Read)
            .before(crate::input::controller::poll_controller),
    );
}

/// Reproduce a short sequence on a hidden test window without controlling the user's
/// mouse or keyboard. Time advances only while the host accepts input.
#[derive(Default)]
struct Playback {
    elapsed: f32,
    books: bool,
    pointer: bool,
}

impl Playback {
    fn step(&mut self, keys: &mut ButtonInput<KeyCode>, seconds: f32) {
        let before = self.elapsed;
        self.elapsed += seconds.min(0.1);
        keys.reset_all();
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
        for (at, key) in [
            (5.0, KeyCode::Tab),
            (6.0, KeyCode::KeyT),
            (7.0, KeyCode::Space),
            (8.5, KeyCode::KeyR),
        ] {
            if before < at && self.elapsed >= at {
                keys.press(key);
            }
        }
    }
}

impl GuestControls {
    #[cfg(feature = "gui")]
    pub(crate) fn menu_mouse_down(&self) -> bool {
        self.buttons.pressed(MouseButton::Left)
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
                WindowEvent::WindowFocused(f) if !f.focused => unfocused = true,
                WindowEvent::KeyboardInput(k) if !k.repeat => {
                    if k.state.is_pressed() {
                        self.held.press(k.key_code);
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
            if !test.pointer {
                self.buttons.reset_all();
            }
            let advance = self.playing || ((test.books || test.pointer) && test.elapsed > 0.);
            test.step(&mut self.held, if advance { seconds } else { 0.0 });
            unfocused = false;
            wheel = 0.0;
        }
        if unfocused {
            self.held.reset_all();
            self.buttons.reset_all();
        }
        self.enabled = !unfocused
            && !self.held.any_pressed([
                KeyCode::AltLeft,
                KeyCode::AltRight,
                KeyCode::ControlLeft,
                KeyCode::ControlRight,
                KeyCode::SuperLeft,
                KeyCode::SuperRight,
            ]);
        if self.enabled { wheel } else { 0.0 }
    }

    fn map(&mut self, inputs: &mut Inputs, cursor: (i32, i32), dragging: bool) {
        use NumberedInput as N;

        let keys = &self.held;
        let camera = [
            (keys.pressed(KeyCode::KeyQ), N::MoveCameraLeft),
            (keys.pressed(KeyCode::KeyE), N::MoveCameraRight),
            (keys.pressed(KeyCode::ArrowUp), N::ControlCameraIncreasePitch),
            (keys.pressed(KeyCode::ArrowDown), N::ControlCameraDecreasePitch),
            (keys.pressed(KeyCode::Equal), N::ControlCameraZoomIn),
            (keys.pressed(KeyCode::Minus), N::ControlCameraZoomOut),
            (self.buttons.pressed(MouseButton::Right), N::CameraControlMode),
        ];
        inputs.guest_camera(
            cursor,
            camera
                .into_iter()
                .filter_map(|(down, n)| (self.enabled && down).then_some(n)),
        );
        self.click = self.enabled && !dragging && self.buttons.just_released(MouseButton::Right);
        #[cfg(feature = "gui")]
        {
            self.quickbar_click = self.enabled && self.buttons.just_released(MouseButton::Left);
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
        self.frame = if self.enabled {
            Input {
                x: axis(KeyCode::KeyD, KeyCode::KeyA),
                y: axis(KeyCode::KeyW, KeyCode::KeyS),
                next: companion.is_none() && keys.just_pressed(KeyCode::Tab),
                companion,
                cycle_enemy: keys.just_pressed(KeyCode::KeyT),
                attack: keys.just_pressed(KeyCode::Space),
                ability: keys.just_pressed(KeyCode::KeyR) || slot.is_some(),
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
    camera: Option<Res<GameCamera>>,
    time: Res<Time<Real>>,
    #[cfg(feature = "gui")] tree: Option<Res<crate::ui::gui::SharedTree>>,
    #[cfg(feature = "gui")] mut commands: Commands,
) {
    let focused = devices.pointer.focused();
    let wheel = controls.read(devices.events.read(), focused, time.delta_secs());
    #[cfg(feature = "gui")]
    if let Some(test) = controls.test.as_ref().filter(|test| test.pointer) {
        let elapsed = test.elapsed;
        super::menu_test::pointer(elapsed, &mut commands, &mut controls.buttons);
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
            if let Some(action) = super::menus::hotkey(&controls.held, t.top()) {
                messages.write(action);
                menu = true;
            }
            if controls.buttons.just_pressed(MouseButton::Left) {
                messages.write(KeyMessage::Other("GUICursorLeftButtonDownMessage"));
            }
            if controls.buttons.just_released(MouseButton::Left) {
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
            controls.map(&mut inputs, cursor, false);
            return;
        }
    }
    controls.map(&mut inputs, cursor, dragging);
    if wheel > 0.0 {
        messages.write(KeyMessage::CameraZoomIn);
    } else if wheel < 0.0 {
        messages.write(KeyMessage::CameraZoomOut);
    }
}

#[derive(Clone, Copy)]
struct Actor {
    id: u32,
    feet: Vec2,
}

fn selected(world: &World) -> Option<Actor> {
    if !rules::has_rules(world) {
        return None;
    }
    let game = rules::rules(world);
    let id = selection::controlled(game.party_state());
    if id == game.hero() {
        return None;
    }
    let feet = game.place(id)?.position.glam().truncate();
    feet.is_finite().then_some(Actor { id, feet })
}

/// A right-click is local steering toward the clicked point. The host still receives
/// only a bounded stick, validates the path, and decides where the companion can move.
#[derive(Clone, Copy)]
struct Walk {
    id: u32,
    goal: Vec2,
    forward: Vec2,
    began: Duration,
}

impl Walk {
    fn start(actor: Actor, goal: Vec2, now: Duration) -> Option<Self> {
        let delta = goal - actor.feet;
        let forward = delta.try_normalize()?;
        (delta.length() <= 25.0).then_some(Self {
            id: actor.id,
            goal,
            forward,
            began: now,
        })
    }

    fn axes(self, actor: Actor, now: Duration, yaw: f32) -> Option<Vec2> {
        let remaining = self.goal - actor.feet;
        if actor.id != self.id
            || now.saturating_sub(self.began) >= Duration::from_secs(6)
            || remaining.length() <= 0.65
            || remaining.dot(self.forward) <= 0.0
        {
            return None;
        }
        let dir = remaining.try_normalize()?;
        let (sin, cos) = yaw.sin_cos();
        let axes = Vec2::new(sin * dir.x - cos * dir.y, cos * dir.x + sin * dir.y);
        Some(axes.clamp(Vec2::NEG_ONE, Vec2::ONE))
    }
}

/// Convert the native portrait rollover to the same party-bar position as F1–F4.
/// Only the topmost portrait movie can request this, never a world-space click.
#[cfg(feature = "gui")]
pub(crate) fn record_click(world: &mut World, slot: Option<u8>, portraits: bool) {
    let portrait = world
        .get_resource::<crate::ui::hud::PointerOverGui>()
        .filter(|_| portraits && slot.is_none() && rules::has_rules(world))
        .and_then(|gui| gui.targeted_player)
        .and_then(|id| {
            paragon_core::game::party::party_bar::party_bar(rules::rules(world))
                .members
                .iter()
                .position(|&member| member == id)
                .map(|i| (i + 1) as u8)
        });
    if let Some(mut guest) = world.get_resource_mut::<GuestControls>() {
        guest.clicked_slot = slot;
        guest.clicked_companion = portrait;
    }
}

/// Called once each frame by the guest transport. The local camera's heading uses
/// the same +X toward +Y game coordinates as the authoritative host's steering.
pub(super) fn sample(world: &mut World, can_act: bool) -> Input {
    let now = world.resource::<Time<Real>>().elapsed();
    let yaw = world.get_resource::<GameCamera>().map_or(0.0, GameCamera::heading);
    let actor = if can_act { selected(world) } else { None };
    let pick = world.get_resource::<UnderCursor>().copied().unwrap_or_default();
    let hostile = match (actor, pick) {
        (Some(actor), UnderCursor::Object(target)) if world.resource::<GuestControls>().click => {
            combat::hostile_to(rules::rules(world), target, actor.id)
        }
        _ => false,
    };
    let mut controls = world.resource_mut::<GuestControls>();
    let controls = &mut *controls;
    let mut input = std::mem::take(&mut controls.frame);
    let click = std::mem::take(&mut controls.click);
    controls.playing = can_act && controls.enabled && yaw.is_finite() && actor.is_some();
    #[cfg(feature = "gui")]
    {
        let clicked = controls.clicked_slot.take();
        let portrait = controls.clicked_companion.take();
        if controls.playing && controls.click_owner == actor.map(|a| a.id) {
            if let Some(index) = portrait {
                input.companion = Some(index);
                input.next = false;
            } else if clicked.is_some() {
                input.slot = clicked;
                input.ability = true;
            }
        }
        controls.quickbar_click &= controls.playing;
        controls.click_owner = actor.filter(|_| controls.quickbar_click).map(|a| a.id);
    }
    let Some(actor) = actor.filter(|_| controls.playing) else {
        controls.destination = None;
        return Input::default();
    };
    input.yaw = yaw;
    if click {
        controls.destination = match pick {
            UnderCursor::Ground { at, can_move: true, .. } => Walk::start(actor, at.truncate(), now),
            _ => None,
        };
        input.attack |= hostile;
    }
    if input.next || input.companion.is_some() || input.attack || input.ability || input.x != 0.0 || input.y != 0.0 {
        controls.destination = None;
    } else if let Some(walk) = controls.destination {
        match walk.axes(actor, now, yaw) {
            Some(axes) => [input.x, input.y] = axes.to_array(),
            None => controls.destination = None,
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
        assert!(controls.frame.attack);
        assert!(w.resource::<Inputs>().is_down(NumberedInput::MoveCameraLeft));
        assert!(!w.resource::<Inputs>().is_down(NumberedInput::MoveCharacterForward));
        assert!(w.resource::<Messages<KeyMessage>>().is_empty());
        assert!(w.resource::<Messages<KeyboardInput>>().is_empty());
        assert!(w.resource::<ButtonInput<KeyCode>>().get_pressed().next().is_none());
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

    #[test]
    fn click_walk_stays_in_world_space_across_orbit_and_stops_before_turning_back() {
        let actor = Actor {
            id: 8,
            feet: Vec2::ZERO,
        };
        let walk = Walk::start(actor, Vec2::Y * 4.0, Duration::ZERO).unwrap();
        for yaw in [0.0, 0.7, std::f32::consts::PI] {
            let axes = walk.axes(actor, Duration::ZERO, yaw).unwrap();
            let packet = Input {
                x: axes.x,
                y: axes.y,
                yaw,
                ..default()
            };
            assert!(Vec2::from_array(packet.direction()).distance(Vec2::Y) < 0.0001);
        }
        for actor in [
            Actor { id: 9, ..actor },
            Actor {
                feet: Vec2::Y * 3.8,
                ..actor
            },
            Actor {
                feet: Vec2::Y * 5.0,
                ..actor
            },
        ] {
            assert!(walk.axes(actor, Duration::ZERO, 0.0).is_none());
        }
        assert!(walk.axes(actor, Duration::from_secs(6), 0.0).is_none());
        assert!(Walk::start(actor, Vec2::X * 50.0, Duration::ZERO).is_none());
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
    fn sampling_never_acts_for_the_hero_or_replays_a_tap_after_pause() {
        let (mut w, id) = party();
        w.ecs_mut().resource_mut::<GuestControls>().frame.attack = true;
        assert!(!sample(w.ecs_mut(), true).attack);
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
