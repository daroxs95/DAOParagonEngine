//! Optional single-simulation co-op. The guest has an independent view and a tightly
//! limited set of orders. Never forward the developer console or remoting API.

pub(crate) mod party;
mod view;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use paragon_coop::{Host, State as GuestState, Status};
use std::sync::mpsc::sync_channel;

#[derive(Resource)]
struct Session {
    host: Host,
    connected: Option<u64>,
    actor: Option<u32>,
    original_title: Option<String>,
}

pub(crate) fn install(app: &mut App) -> Result<(), String> {
    let Some(token) = std::env::var_os("PARAGON_COOP_TOKEN") else {
        return Ok(());
    };
    let token = token.into_string().map_err(|_| "Invalid co-op invite".to_owned())?;
    let host = Host::start(token, include_str!("guest.html")).map_err(|e| format!("Cannot start co-op: {e}"))?;
    let (tx, rx) = sync_channel::<view::Frame>(1);
    let encoder = host.bridge();
    std::thread::Builder::new()
        .name("companion-video".into())
        .spawn(move || {
            while let Ok(frame) = rx.recv() {
                if let Err(e) = encoder.encode(frame.session, frame.width, frame.height, &frame.rgb) {
                    warn!("Guest frame dropped: {e}");
                }
            }
        })
        .map_err(|e| format!("Cannot start co-op video: {e}"))?;
    view::install(app, tx);
    app.insert_resource(Session {
        host,
        connected: None,
        actor: None,
        original_title: None,
    });
    app.add_systems(
        Update,
        drive
            .after(crate::frame::InputDispatchSet)
            .before(crate::frame::WorldPassSet),
    );
    Ok(())
}

fn title(world: &mut World, original: &mut Option<String>, label: Option<&str>) {
    let mut windows = world.query_filtered::<&mut Window, With<PrimaryWindow>>();
    if let Ok(mut window) = windows.single_mut(world) {
        let base = original.get_or_insert_with(|| window.title.clone());
        window.title = label.map_or_else(|| base.clone(), |name| format!("{base}  |  P2 · {name}"));
    }
}

fn drive(world: &mut World) {
    let Some(session) = world.get_resource::<Session>() else {
        return;
    };
    let stop = world.get_resource::<ButtonInput<KeyCode>>().is_some_and(|keys| {
        keys.any_pressed([KeyCode::ControlLeft, KeyCode::ControlRight])
            && keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight])
            && keys.just_pressed(KeyCode::F12)
    });
    let bridge = session.host.bridge();
    let controls = if stop { None } else { bridge.input() };
    let now = controls.map(|(id, _)| id);
    if session.connected != now || stop {
        // A fast reconnect can completely fit between two frames. Release the previous seat first.
        party::drive(world, None);
        *world.resource_mut::<view::GuestView>() = default();
        let mut session = world.remove_resource::<Session>().unwrap();
        session.actor = None;
        session.connected = now;
        title(world, &mut session.original_title, now.map(|_| "Connected"));
        if stop {
            info!("Co-op closed by host");
            return;
        }
        world.insert_resource(session);
    }
    let Some((id, input)) = controls else { return };
    let guest = party::drive(
        world,
        Some(party::GuestInput {
            direction: Vec2::from_array(input.direction()),
            cycle: input.next,
            attack: input.attack,
            ability: input.ability,
        }),
    );
    if world.resource::<Session>().actor != guest.actor {
        world.resource_scope(|world, mut session: Mut<Session>| {
            session.actor = guest.actor;
            title(
                world,
                &mut session.original_title,
                Some(if guest.actor.is_some() { &guest.name } else { "Waiting" }),
            );
        });
    }
    let camera = &mut *world.resource_mut::<view::GuestView>();
    camera.session = id;
    camera.focus = guest.actor.map(|_| crate::coords::to_game(guest.position).to_array());
    camera.yaw = input.yaw;
    camera.distance = input.zoom;
    let health = if guest.max_hp > 0.0 {
        (100.0 * guest.hp / guest.max_hp).round().clamp(0.0, 100.0) as u8
    } else {
        0
    };
    bridge.status(
        id,
        Status {
            state: if guest.actor.is_none() {
                GuestState::Waiting
            } else if guest.paused {
                GuestState::Paused
            } else {
                GuestState::Playing
            },
            name: guest.name,
            health,
            message: guest.status.to_owned(),
            ability: guest.ability,
        },
    );
}
