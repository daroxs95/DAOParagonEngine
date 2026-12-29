//! Player 1 owns the campaign. Each guest renders a local replica and submits
//! orders for a disjoint group of existing party members.
pub(crate) mod controls;
#[cfg(feature = "gui")]
pub(crate) mod dialogue;
#[cfg(feature = "gui")]
pub(crate) mod events;
#[cfg(feature = "gui")]
pub(crate) mod gear;
#[cfg(feature = "gui")]
pub(crate) mod leveling;
#[cfg(feature = "gui")]
mod menu_test;
#[cfg(feature = "gui")]
pub(crate) mod menus;
pub(crate) mod party;
pub(crate) mod replica;
#[cfg(feature = "gui")]
pub(crate) mod scene;
pub(crate) mod status;
#[cfg(feature = "gui")]
pub(crate) mod title;

use crate::{
    frame::{InputDispatchSet, WorldPassSet},
    save::{capture::save_slots, savegame},
    scripting::rules,
    settings::{Settings, unicode},
    world::level::ShownArea,
};
use bevy::{prelude::*, window::PrimaryWindow};
use paragon_coop::{Client, GuestUpdate, Host, Input, Invite, SAVE_NAME, Snapshot};
use paragon_core::gui::GameMode;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const UPDATE_STEP: Duration = Duration::from_millis(33);
pub(crate) enum Mode {
    Solo,
    Host(Host),
    Guest(Client, u32),
}

fn scratch(settings: &Settings) -> Result<PathBuf, String> {
    let path = std::env::var_os("PARAGON_COOP_SCRATCH")
        .map(PathBuf::from)
        .ok_or("Missing guest test profile")?;
    if path.parent() != Some(std::env::temp_dir().as_path())
        || !path
            .file_name()
            .is_some_and(|s| s.to_string_lossy().starts_with("Paragon-native-"))
        || !path.symlink_metadata().is_ok_and(|m| m.is_dir() && !m.is_symlink())
        || settings.saves_dir.as_ref() != Some(&path)
        || paragon_assets::profile_folder().as_ref() != Some(&path)
    {
        return Err("The native guest needs a separate temporary profile".to_string());
    }
    Ok(path)
}

fn receive_save(root: &std::path::Path, data: &[u8], slot: u32) -> Result<(String, PathBuf), String> {
    let dir = root.join("Characters/Companion/Saves").join(format!("Slot_{slot}"));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Only destinations chosen by this instance. Never replace a file or load a co-save from the peer.
    let path = dir.join("savegame.das");
    let mut file = std::fs::File::create_new(&path).map_err(|e| e.to_string())?;
    file.write_all(data)
        .and_then(|_| file.flush())
        .map_err(|e| e.to_string())?;
    Ok((format!("own:Companion/Slot_{slot}"), path))
}

/// Called before the engine builds its resource index or opens PARAGON_LOAD.
pub(crate) fn preload(settings: &Settings) -> Result<Mode, String> {
    let host = std::env::var("PARAGON_COOP_HOST").ok();
    let join = std::env::var("PARAGON_COOP_JOIN").ok();
    if host.is_none() && join.is_none() {
        return Ok(Mode::Solo);
    }
    if !settings.no_mods {
        return Err("Use the native co-op launchers with mods disabled".into());
    }
    let slot = unicode(settings.startup.load.as_deref()).ok_or("Choose a save with the co-op launcher")?;
    match (host, join) {
        (Some(code), None) => {
            let invite = Invite::parse(&code).map_err(|e| e.to_string())?;
            let file = savegame::save_path(slot).ok_or("The selected campaign save is missing")?;
            let save = std::fs::read(file).map_err(|e| e.to_string())?;
            Ok(Mode::Host(
                Host::start(invite, save).map_err(|e| format!("Cannot host game: {e}"))?,
            ))
        }
        (None, Some(code)) if slot == SAVE_NAME => {
            let profile = scratch(settings)?;
            let invite = Invite::parse(&code).map_err(|e| e.to_string())?;
            let ip = std::env::var("PARAGON_COOP_INTERFACE")
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or("Missing co-op interface")?;
            let (client, epoch, save) =
                Client::connect(&invite, ip).map_err(|e| format!("Could not join Player 1: {e}"))?;
            receive_save(&profile, &save, 1)?;
            Ok(Mode::Guest(client, epoch))
        }
        _ => Err("Use a single native co-op role".into()),
    }
}

#[derive(Resource)]
pub(crate) struct Hosting {
    host: Host,
    #[cfg(feature = "gui")]
    dialogue: dialogue::HostDialogue,
    #[cfg(feature = "gui")]
    director: scene::Director,
    room: Option<paragon_coop::launch::lobby::Room>,
    players: BTreeMap<u64, Player>,
    last: Option<Instant>,
    area: Option<u32>,
    roster: Option<Vec<u32>>,
    generation: Option<u32>,
    initial: bool,
    held: bool,
    refresh_after: Option<Instant>,
    trace: Trace,
}

#[derive(Default)]
struct Player {
    preferred: [Option<u32>; 4],
    equipment: Option<(u32, paragon_coop::EquipmentResult)>,
}

impl Hosting {
    fn new(host: Host) -> Self {
        Self {
            host,
            #[cfg(feature = "gui")]
            dialogue: default(),
            #[cfg(feature = "gui")]
            director: default(),
            room: None,
            players: default(),
            last: None,
            area: None,
            roster: None,
            generation: None,
            initial: true,
            held: false,
            refresh_after: None,
            trace: Trace::new(),
        }
    }
}

#[derive(Resource)]
struct Joining {
    client: Client,
    orbit: Option<(f32, f32, f32)>,
    epoch: u32,
    pending: Option<(u32, Vec<u8>)>,
    trace: Trace,
}

impl Joining {
    fn new(client: Client, epoch: u32) -> Self {
        Self {
            client,
            epoch,
            orbit: None,
            pending: None,
            trace: Trace::new(),
        }
    }
}

/// A lobby guest returns to the same title. A standalone guest has no title to return to.
#[derive(Resource)]
struct Leaving(Instant);

fn finish_guest(world: &mut World) {
    if world
        .get_resource::<Leaving>()
        .is_some_and(|s| s.0.elapsed() >= Duration::from_secs(4))
    {
        world.remove_resource::<Leaving>();
        #[cfg(feature = "gui")]
        if title::guest::root(world).is_some() {
            rules::rules_mut(world).return_to_start_menu(false);
            return;
        }
        world.write_message(AppExit::Success);
    }
}

pub(crate) fn install(app: &mut App, mode: Mode) {
    #[cfg(feature = "gui")]
    events::install(app);
    #[cfg(feature = "gui")]
    menu_test::install(app, &mode);
    controls::install(app);
    app.add_systems(Update, (guest_frame, finish_guest).chain().before(InputDispatchSet));
    app.add_systems(Update, host_frame.after(InputDispatchSet).before(WorldPassSet));
    match mode {
        Mode::Solo => {}
        Mode::Host(host) => {
            app.insert_resource(Hosting::new(host));
        }
        Mode::Guest(client, epoch) => {
            controls::activate(app.world_mut(), false);
            app.insert_resource(Joining::new(client, epoch));
        }
    }
}

fn caption(world: &mut World, role: &str, message: &str) {
    let mut windows = world.query_filtered::<&mut Window, With<PrimaryWindow>>();
    if let Ok(mut window) = windows.single_mut(world) {
        let t = format!("Dragon Age  |  {role}  |  {message}");
        if window.title != t {
            window.title = t;
        }
    }
}

fn in_play(world: &World) -> bool {
    !party::loading(world) && rules::rules(world).game_mode_controller().mode().is_explore_or_combat()
}

fn returned_to_menu(world: &World) -> bool {
    #[cfg(feature = "gui")]
    if world
        .get_resource::<crate::ui::gui::SharedTree>()
        .is_some_and(|tree| tree.lock().front_end == 0)
    {
        return true;
    }
    rules::has_rules(world) && rules::rules(world).game_mode_controller().mode() == GameMode::Pregame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_and_loads_can_resume_but_the_title_screen_ends_the_campaign() {
        let mut game = paragon_core::world::World::default();
        for mode in [
            GameMode::Explore,
            GameMode::Gui,
            GameMode::Loading,
            GameMode::Dialog,
            GameMode::Dead,
        ] {
            game.game_mode_controller_mut().set_mode_for_test(mode);
            assert!(!returned_to_menu(game.ecs()));
        }
        game.game_mode_controller_mut().set_mode_for_test(GameMode::Pregame);
        assert!(returned_to_menu(game.ecs()));
        #[cfg(feature = "gui")]
        {
            game.game_mode_controller_mut().set_mode_for_test(GameMode::Explore);
            let tree = crate::ui::gui::SharedTree::default();
            tree.lock().front_end = 0;
            game.ecs_mut().insert_resource(tree);
            assert!(returned_to_menu(game.ecs()));
        }
    }

    #[test]
    fn publication_keeps_cadence_across_frame_boundaries_and_skips_missed_ticks() {
        let start = Instant::now();
        let mut last = None;
        let sent = (0..100)
            .filter(|i| publication_due(&mut last, start + Duration::from_millis(i * 10)))
            .count();
        assert_eq!(sent, 31);
        let resumed = start + Duration::from_secs(5);
        assert!(publication_due(&mut last, resumed));
        assert!(!publication_due(&mut last, resumed + Duration::from_millis(1)));
    }

    #[test]
    fn closing_the_guest_gives_one_success_exit_after_the_notice() {
        let mut app = App::new();
        app.insert_resource(Leaving(Instant::now()));
        finish_guest(app.world_mut());
        assert_eq!(app.should_exit(), None);
        app.insert_resource(Leaving(Instant::now() - Duration::from_secs(5)));
        finish_guest(app.world_mut());
        assert_eq!(app.should_exit(), Some(AppExit::Success));
        assert!(!app.world().contains_resource::<Leaving>());
    }
}

fn checkpoint(world: &World) -> Result<Vec<u8>, String> {
    let (mut save, _) = save_slots::capture_game(world)?;
    let w = rules::rules(world);
    crate::save::savewrite::quirks(&mut save, &|id| w.activity(id).is_some_and(|a| a.deactivating));
    let bytes = world
        .get_resource::<savegame::LoadedGame>()
        .and_then(|g| g.raw.as_ref())
        .ok_or("Missing campaign base")?;
    Ok(save.write_original(&bytes.bytes)?.bytes)
}

fn end_host(world: &mut World, session: &Hosting, message: &str) {
    #[cfg(feature = "gui")]
    world.remove_resource::<paragon_core::game::carry_out::GuestConversation>();
    status::show(world, "");
    if session.held && rules::has_rules(world) {
        rules::rules_mut(world).set_paused(false, false);
    }
    party::release_all(world);
    caption(world, "Solo", message);
    eprintln!("Co-op ended. {message}");
}

// Keep the remainder when a frame lands slightly after the network deadline.
// After a stall send one current snapshot, never a burst of old frames.
fn publication_due(last: &mut Option<Instant>, now: Instant) -> bool {
    if let Some(previous) = *last {
        let elapsed = now.saturating_duration_since(previous);
        if elapsed < UPDATE_STEP {
            return false;
        }
        *last = Some(if elapsed < UPDATE_STEP * 2 {
            previous + UPDATE_STEP
        } else {
            now
        });
    } else {
        *last = Some(now);
    }
    true
}

fn host_frame(world: &mut World) {
    #[cfg(feature = "gui")]
    title::finish_opening(world);
    let Some(mut session) = world.remove_resource::<Hosting>() else {
        return;
    };
    #[cfg(feature = "gui")]
    let mut effects = events::drain(world);
    // Pregame unloads the campaign. The Escape menu only pauses it.
    // Drop the listener even if there is no guest or the new world has no actors.
    if returned_to_menu(world) {
        end_host(world, &session, "Session closed");
        return;
    }
    let shortcut = |key| {
        world.get_resource::<ButtonInput<KeyCode>>().is_some_and(|keys| {
            keys.any_pressed([KeyCode::ControlLeft, KeyCode::ControlRight])
                && keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight])
                && keys.just_pressed(key)
        })
    };
    let refresh = shortcut(KeyCode::F11)
        || session.trace.refresh_due()
        || session.refresh_after.is_some_and(|at| Instant::now() >= at);
    if shortcut(KeyCode::F12) {
        end_host(world, &session, "Closed by host");
        return;
    }
    if session.room.as_ref().is_some_and(|room| room.closed()) {
        end_host(world, &session, "Lobby closed");
        return;
    }
    if in_play(world) {
        let generation = world.get_resource::<rules::RulesReplaced>().map_or(0, |r| r.0);
        // An unrelated user-selected save must never silently become part of this session.
        if session
            .generation
            .replace(generation)
            .is_some_and(|last| last != generation)
        {
            end_host(world, &session, "Save changed. Start a fresh session.");
            return;
        }
        // The guest can only map characters already present in its checkpoint.
        // Reorderings of the same party do not need a reload.
        let mut roster = rules::rules(world).party_state().membership.active().to_vec();
        roster.sort_unstable();
        let roster_changed = session.roster.as_ref().is_some_and(|old| *old != roster);
        if let Some(area) = world.get_resource::<ShownArea>().and_then(|a| a.0)
            && (session.area.replace(area).is_some_and(|last| last != area)
                || roster_changed
                || (refresh && !session.players.is_empty() && !session.initial))
        {
            party::release_all(world);
            match checkpoint(world).and_then(|data| session.host.checkpoint(data).map_err(|e| e.to_string())) {
                Ok(()) => {
                    if session.trace.enabled {
                        eprintln!("NATIVE checkpoint published");
                    }
                    #[cfg(feature = "gui")]
                    {
                        session.dialogue = default();
                        session.director = default();
                        // These orders were collected during the previous epoch.
                        effects.clear();
                        world.remove_resource::<paragon_core::game::carry_out::GuestConversation>();
                    }
                    session.initial = true;
                    session.refresh_after = None;
                    for player in session.players.values_mut() {
                        player.equipment = None;
                    }
                    session.last = None;
                }
                Err(e) => {
                    eprintln!("Cannot share new area: {e}");
                    end_host(world, &session, "Could not sync the new area");
                    return;
                }
            }
        }
        if world.get_resource::<ShownArea>().is_some_and(|a| a.0.is_some()) {
            session.roster = Some(roster);
        }
    }
    let inputs = session.host.inputs();
    // Release every departing player's claims before allocating any new ones.
    // Preserve preferences across checkpoint barriers, never across connections.
    session.players.retain(|&id, _| {
        if !inputs.iter().any(|&(peer, _)| peer == id) {
            party::drive_for(world, id, None);
        }
        session.host.player_number(id).is_some()
    });
    let count = session.players.len();
    for &(peer, _) in &inputs {
        session.players.entry(peer).or_default();
    }
    if session.players.len() != count {
        session.last = None;
    }
    #[cfg(feature = "gui")]
    session.dialogue.update(world, &inputs, &session.host);
    #[cfg(feature = "gui")]
    session.host.broadcast(&effects);
    // A late join or a slow guest never stalls an already active group.
    // Preserve user pause independently from the initial load barrier.
    if session.initial && in_play(world) {
        if !inputs.is_empty() {
            if session.held {
                rules::rules_mut(world).set_paused(false, false);
                session.held = false;
            }
            session.initial = false;
        } else if !session.held && !rules::rules(world).paused() {
            session.held = rules::rules_mut(world).set_paused(true, false);
        }
    }
    let lobby = session.room.as_ref().map(|room| {
        let chord = |key| {
            in_play(world)
                && world.get_resource::<ButtonInput<KeyCode>>().is_some_and(|keys| {
                    keys.any_pressed([KeyCode::ControlLeft, KeyCode::ControlRight]) && keys.just_pressed(key)
                })
        };
        let full = session.host.full();
        let accept = chord(KeyCode::KeyY);
        let mut decline = chord(KeyCode::KeyN);
        // A newly recruited party member might not exist in the original save.
        // Refresh before the helper can release a late joiner's credential.
        if accept
            && !decline
            && !full
            && !session.initial
            && room.awaiting_approval()
            && let Err(e) =
                checkpoint(world).and_then(|save| session.host.refresh_join_save(save).map_err(|e| e.to_string()))
        {
            eprintln!("Cannot prepare a late join: {e}");
            decline = true;
        }
        room.update(full, accept, decline)
    });
    let prompt = lobby
        .as_deref()
        .filter(|s| s.starts_with("Join ") || s.starts_with("Joining"));
    if inputs.is_empty() {
        let text = prompt.unwrap_or_else(|| {
            if session.host.connected() {
                "Waiting for guests to load"
            } else if let Some(text) = lobby.as_deref() {
                text
            } else if session.initial {
                "Waiting for a guest"
            } else {
                "Guests disconnected"
            }
        });
        caption(world, "Player 1", &format!("{text}  |  Ctrl+Shift+F12 for solo"));
        status::show(world, text);
        world.insert_resource(session);
        return;
    }
    // Apply every player's inputs before capturing any player's view of this tick.
    // A simultaneous conflict has a stable connection-order tie break on the host.
    let mut views = Vec::with_capacity(inputs.len());
    for (peer, input) in inputs {
        let player = session.players.get_mut(&peer).unwrap();
        let guest = party::drive_for(
            world,
            peer,
            Some(party::GuestInput {
                preferred: player.preferred,
                direction: Vec2::from_array(input.direction()),
                cycle: input.next,
                companion: input.companion,
                cycle_enemy: input.cycle_enemy,
                action: input,
            }),
        );
        if guest.actor.is_some() {
            player.preferred = std::array::from_fn(|i| guest.selection.get(i).copied());
        }
        // Let both writes from a drag arrive before refreshing the guest's save.
        // Never carry an item or level request across a change of actor or epoch.
        #[cfg(feature = "gui")]
        if let Some(action) = input.gear {
            let result = if let Some(actor) = guest.actor
                && (!guest.paused || guest.tactical_pause)
                && input.caster == Some(actor)
                && !input.changes_party()
            {
                gear::apply(world, actor, action)
            } else {
                Default::default()
            };
            if input.seq != 0
                && matches!(
                    action,
                    paragon_coop::GearAction::Equip { .. } | paragon_coop::GearAction::Unequip { .. }
                )
            {
                player.equipment = Some((
                    input.seq,
                    paragon_coop::EquipmentResult {
                        done: result.done,
                        sound_row: result.sound_row.and_then(|row| row.try_into().ok()),
                        flash_full: result.flash_full,
                    },
                ));
            }
            let changed = result.done;
            if session.trace.enabled {
                eprintln!("NATIVE gear action {action:?} accepted={changed} result={result:?}");
            }
            if changed
                || matches!(
                    action,
                    paragon_coop::GearAction::LevelUp { .. } | paragon_coop::GearAction::AutoLevelUp
                )
            {
                session.refresh_after = Some(Instant::now() + Duration::from_millis(450));
            }
        }
        views.push((peer, guest, input));
    }
    if publication_due(&mut session.last, Instant::now()) {
        #[cfg(feature = "gui")]
        let current_scene = session.director.capture(world, session.area, session.generation);
        let mut labels = Vec::new();
        let mut unassigned = false;
        for (peer, mut guest, input) in views {
            let Some(number) = session.host.player_number(peer) else {
                continue;
            };
            // A scene has its own presentation clock. Orders stay disabled until we
            // have checked the campaign generation and resumed a playable world.
            let mut state = if in_play(world) {
                party::refresh_pause(world, &mut guest);
                replica::capture(world, guest.actor, guest.paused).unwrap_or_default()
            } else {
                Snapshot::default()
            };
            if state.actor.is_some() && state.actor == guest.actor {
                state.selection = guest
                    .selection
                    .iter()
                    .copied()
                    .filter(|&id| {
                        state
                            .units
                            .iter()
                            .any(|u| u.id == id && u.party && !u.dead && u.hp >= 1.0)
                    })
                    .collect();
            }
            if state.actor.is_some() {
                state.destinations = controls::destinations(world, state.selected());
            }
            state.tactical_pause = state.actor.is_some() && guest.tactical_pause;
            state.equipment = session.players[&peer].equipment;
            if state.accepts_input() {
                state.aim = guest.aim;
            }
            state.message = status::message(world, &guest);
            #[cfg(feature = "gui")]
            session.dialogue.publish(&mut state, peer);
            #[cfg(feature = "gui")]
            if let Some((scene, ms)) = &current_scene {
                state.scene = Some(scene.clone());
                state.world_ms = *ms;
                state.paused = true;
            }
            // Match on stable IDs after choosing this player's nearest objects.
            // Distance sorting alone would reshuffle unchanged records each frame.
            state.units.sort_unstable_by_key(|u| u.id);
            state.props.sort_unstable_by_key(|p| p.id);
            labels.push(if guest.actor.is_some() {
                format!("P{number}  {}  {:.0}/{:.0} HP", guest.name, guest.hp, guest.max_hp)
            } else {
                unassigned = true;
                format!("P{number} connected")
            });
            session
                .trace
                .record(world, "host", &state, guest.actor, Some(guest.position), input);
            if let Err(e) = session.host.publish_to(peer, state) {
                eprintln!("Cannot sync party: {e}");
                end_host(world, &session, "Invalid party state");
                return;
            }
        }
        if let Some(lobby) = &lobby
            && !session.host.full()
        {
            labels.push(lobby.clone());
        }
        caption(world, "Player 1", &labels.join("  |  "));
        let hint = if unassigned && in_play(world) && !rules::rules(world).paused() {
            "Free a companion for each guest"
        } else {
            ""
        };
        status::show(world, prompt.unwrap_or(hint));
    }
    world.insert_resource(session);
}

fn open_checkpoint(root: &std::path::Path, data: &[u8], epoch: u32) -> Result<savegame::LoadedGame, String> {
    let (name, path) = receive_save(root, data, epoch)?;
    let loaded = savegame::open_with_saves_dir(&name, Some(root))?;
    // The parser owns the bytes. Do not retain a growing collection of area saves.
    std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(loaded)
}

fn load_next(world: &mut World, data: &[u8], epoch: u32) -> Result<(), String> {
    #[cfg(feature = "gui")]
    let lobby = title::guest::root(world).map(std::path::Path::to_owned);
    #[cfg(not(feature = "gui"))]
    let lobby: Option<PathBuf> = None;
    let root = lobby.map_or_else(|| scratch(world.resource::<Settings>()), Ok)?;
    let loaded = open_checkpoint(&root, data, epoch)?;
    replica::reset(world);
    savegame::loading::load_opened(world, loaded)?;
    Ok(())
}

/// Only send targets assigned by the most recent snapshot. An unmapped click
/// must not become an attack on the nearest creature or change companions.
fn prepare_action(world: &World, mut keys: Input, state: &Snapshot) -> Input {
    use paragon_coop::AimPick;
    if keys.changes_party() {
        return Input {
            next: keys.next,
            companion: keys.companion,
            selection: keys.selection,
            inclusive: keys.inclusive,
            toggle_all: keys.toggle_all,
            ..Default::default()
        };
    }
    if let Some((generation, AimPick::Object(id))) = keys.pick {
        keys.pick = replica::host_id(world, id).map(|target| (generation, AimPick::Object(target)));
    }
    if keys.pick.is_some() || keys.ability {
        keys.interact = None;
        keys.attack = false;
        keys.attack_target = None;
    } else if let Some(local) = keys.attack_target {
        keys.attack_target = replica::host_id(world, local);
        keys.attack = keys.attack_target.is_some();
    } else if let Some(local) = keys.interact {
        keys.interact = replica::host_id(world, local);
    }
    if keys.pause.is_some() {
        keys.pause = Some(!state.tactical_pause);
    }
    if keys.pause.is_some()
        || keys.pick.is_some()
        || keys.ability
        || keys.attack
        || keys.interact.is_some()
        || keys.gear.is_some()
        || keys.walk.is_some()
    {
        keys.caster = state.actor;
    }
    keys
}

#[cfg(feature = "gui")]
fn pending_edit(world: &mut World, state: &Snapshot) -> Option<Input> {
    let actor = rules::has_rules(world)
        .then(|| paragon_core::game::party::selection::controlled(rules::rules(world).party_state()))
        .filter(|&local| state.accepts_input() && replica::host_id(world, local) == state.actor);
    gear::request(world, actor, state)
}

fn end_guest(world: &mut World, error: Option<&str>) {
    #[cfg(feature = "gui")]
    scene::stop(world);
    if error.is_some() {
        #[cfg(feature = "gui")]
        let standalone = title::guest::root(world).is_none();
        #[cfg(not(feature = "gui"))]
        let standalone = true;
        if standalone {
            world.write_message(AppExit::error());
            return;
        }
    }
    controls::sync_aim(world, None, None);
    #[cfg(feature = "gui")]
    {
        world.remove_resource::<dialogue::GuestDialogue>();
        menus::close(world);
    }
    replica::suspend(world);
    let message = error.unwrap_or("Session ended");
    status::show(world, message);
    caption(world, "Guest", message);
    world.insert_resource(Leaving(Instant::now()));
}

#[cfg(feature = "gui")]
fn present_effects(world: &mut World, cues: &[paragon_coop::PresentationEvent], visible: bool) {
    // Drop obscured hit effects. Preserve notifications and lasting changes
    // so a buff ending while the inventory is open cannot remain on screen.
    for event in cues {
        if visible || !event.transient() {
            events::play(world, event);
        }
    }
}

fn guest_frame(world: &mut World) {
    #[cfg(feature = "gui")]
    title::guest::update(world);
    let Some(mut guest) = world.remove_resource::<Joining>() else {
        return;
    };
    #[cfg(feature = "gui")]
    let (update, cues) = guest.client.poll_frame();
    #[cfg(not(feature = "gui"))]
    let update = guest.client.poll();
    #[cfg(feature = "gui")]
    scene::receive(world, &update);
    #[cfg(feature = "gui")]
    let reply = dialogue::receive(world, &update);
    if matches!(update, GuestUpdate::Offline) {
        end_guest(world, None);
        return;
    }
    let mut input = None;
    let mut label = String::from("Loading host's area...");
    let mut sampled = false;
    match update {
        GuestUpdate::Checkpoint(epoch, bytes) => {
            #[cfg(feature = "gui")]
            menus::close(world);
            if guest.orbit.is_none() {
                guest.orbit = world
                    .get_resource::<crate::camera::GameCamera>()
                    .filter(|c| c.is_placed())
                    .map(|c| (c.yaw(), c.rig.measured_pitch(), c.controller.setting()));
            }
            guest.pending = Some((epoch, bytes));
        }
        #[cfg(feature = "gui")]
        GuestUpdate::World(state) if guest.pending.is_none() && menus::open(world) => {
            present_effects(world, &cues, false);
            controls::sync_aim(world, None, None);
            // A guest can read the local book without giving up the seat or pausing the host.
            controls::sample(world, false);
            sampled = true;
            input = Some(pending_edit(world, &state).unwrap_or_default());
            let feedback = gear::feedback(world);
            label = feedback.unwrap_or("Esc to return").into();
            status::show(world, feedback.unwrap_or(""));
        }
        GuestUpdate::World(state) if guest.pending.is_none() && in_play(world) => {
            #[cfg(feature = "gui")]
            events::prepare_actions(world, &state, &cues);
            let actor = match replica::apply_frame(world, &state) {
                Ok(actor) => actor,
                Err(message) => {
                    // A client with a mismatched save cannot acknowledge this scene or keep the seat.
                    eprintln!("Cannot join this session. {message}");
                    guest.client.submit(guest.epoch, None);
                    end_guest(world, Some(message));
                    return;
                }
            };
            controls::sync_destinations(world, &state);
            #[cfg(feature = "gui")]
            present_effects(world, &cues, !state.units.is_empty());
            let playable = actor.is_some() && state.accepts_input();
            if actor.is_some()
                && let Some((yaw, pitch, zoom)) = guest.orbit.take()
                && let Some(mut camera) = world.get_resource_mut::<crate::camera::GameCamera>()
            {
                camera.set_view(Some(yaw), Some(pitch), Some(zoom));
            }
            controls::sync_aim(world, actor.filter(|_| playable), state.aim.filter(|_| playable));
            let keys = controls::sample(world, playable);
            #[cfg(feature = "gui")]
            let keys = menus::take_talent(world, actor.filter(|_| playable), keys);
            let keys = prepare_action(world, keys, &state);
            #[cfg(feature = "gui")]
            let keys = pending_edit(world, &state).unwrap_or(keys);
            replica::predict_movement(world, actor.filter(|_| playable), &state, keys);
            sampled = true;
            // A neutral packet is also the acknowledgement that this save finished loading.
            input = Some(if playable { keys } else { Input::default() });
            label = if !state.message.is_empty() {
                state.message.clone()
            } else if playable {
                "Space pause  ·  Tab switch  ·  1–0 ability  ·  P talents  ·  M map  ·  Esc menu".into()
            } else {
                "Waiting for a companion".into()
            };
            #[cfg(feature = "gui")]
            let feedback = gear::feedback(world);
            #[cfg(not(feature = "gui"))]
            let feedback: Option<&str> = None;
            status::show(
                world,
                if playable && state.message.is_empty() {
                    feedback.unwrap_or("")
                } else {
                    &label
                },
            );
            guest.trace.record(world, "guest", &state, actor, None, keys);
        }
        _ => {
            replica::suspend(world);
        }
    }
    if !sampled {
        controls::sync_aim(world, None, None);
        controls::sample(world, false);
        status::show(world, &label);
    }
    if guest.pending.is_some()
        && in_play(world)
        && let Some((epoch, save)) = guest.pending.take()
    {
        if let Err(e) = load_next(world, &save, epoch) {
            eprintln!("Unable to load new area: {e}");
            end_guest(world, Some("Could not load the host’s area"));
            return;
        }
        guest.epoch = epoch;
        if guest.trace.enabled {
            eprintln!("NATIVE checkpoint received {epoch}");
        }
        input = None;
    }
    #[cfg(feature = "gui")]
    if let Some(reply) = reply {
        input = Some(reply);
    }
    guest.client.submit(guest.epoch, input);
    caption(world, &format!("Player {}", guest.client.player_number()), &label);
    world.insert_resource(guest);
}

// Useful for the screenshot-and-exit test of two windowed processes. No invitation or save data in logs.
struct Trace {
    enabled: bool,
    refresh: Option<Instant>,
    last: Option<Instant>,
    previous: Option<u32>,
    notice: String,
}
impl Trace {
    fn new() -> Self {
        Self {
            refresh: None,
            enabled: std::env::var_os("PARAGON_SCREENSHOT").is_some()
                && std::env::var_os("PARAGON_COOP_TEST_INPUT").is_some(),
            last: None,
            previous: None,
            notice: String::new(),
        }
    }
    fn refresh_due(&mut self) -> bool {
        if self.refresh.is_some_and(|t| t.elapsed() > Duration::from_secs(12)) {
            self.refresh = None;
            return true;
        }
        false
    }
    fn record(
        &mut self,
        world: &World,
        role: &str,
        state: &Snapshot,
        actor: Option<u32>,
        feet: Option<Vec3>,
        keys: Input,
    ) {
        if !self.enabled {
            return;
        }
        if role == "host" && self.last.is_none() && std::env::var_os("PARAGON_COOP_TEST_REFRESH").is_some() {
            self.refresh = Some(Instant::now());
        }
        if self.previous == actor
            && self.notice == state.message
            && self.last.is_some_and(|t| t.elapsed() < Duration::from_millis(450))
            && !keys.attack
            && !keys.changes_party()
            && !keys.ability
            && keys.pick.is_none()
        {
            return;
        }
        self.last = Some(Instant::now());
        self.previous = actor;
        self.notice.clone_from(&state.message);
        let heading = world
            .get_resource::<crate::camera::GameCamera>()
            .map_or(0., |c| c.heading());
        let w = rules::rules(world);
        let position = feet
            .map(crate::coords::to_game)
            .map(|p| p.to_array())
            .or_else(|| actor.and_then(|id| w.place(id)).map(|p| p.position.to_array()));
        eprintln!(
            "NATIVE {role} tick={} units={} actor={actor:?} pos={position:?} camera={heading:.2} paused={} motion={:.1} next={} attack={} skill={} aim={:?} pick={:?} cooldowns={} selected={:?} moving={:?} {}",
            state.world_ms,
            state.units.len(),
            state.paused,
            keys.y,
            keys.next,
            keys.attack,
            keys.ability,
            state.aim,
            keys.pick,
            state.cooldowns.len(),
            state.selected(),
            state
                .units
                .iter()
                .filter(|u| u.moving && state.selected().contains(&u.id))
                .map(|u| u.id)
                .collect::<Vec<_>>(),
            state.message
        );
    }
}
