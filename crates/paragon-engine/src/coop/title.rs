//! The native title movie supplies the controls for browsing saves and lobbies.
//! Only the bundled networking helpers are launched, without a console.
use bevy::prelude::*;
use paragon_gui::patch::{self as swf, Op, Placement, Value, do_op, function, join, push};
use paragon_gui::player::{ExternalValue as Val, Gui};
use std::io;
use std::process::Command;

const PANEL: &str = "StartMenu.ms_StartMenuButtons";
const ORIGINAL: [&str; 10] = [
    "ResumeButton",
    "NewGameButton",
    "LoadGameButton",
    "DownloadableContentButton",
    "ModuleButton",
    "ScreenshotsButton",
    "OptionsButton",
    "PluginSettingsButton",
    "CreditsButton",
    "QuitButton",
];
// Reuse the game's native controls across all pages. No remote data becomes
// ActionScript, a variable path or a command name.
const ROWS: [&str; 11] = [
    "MultiplayerButton",
    "Lobby0",
    "Lobby1",
    "Lobby2",
    "Lobby3",
    "Lobby4",
    "Lobby5",
    "Lobby6",
    "Lobby7",
    "Lobby8",
    "Lobby9",
];
const PAGE: usize = 5;

fn root() -> Vec<u8> {
    join(&[push(&[Value::text("_root")]), do_op(Op::GetVariable)])
}

/// Add sibling instances of the menu's existing push button. The only notification
/// from the movie is a fixed ID written by each button's normal activation callback.
pub(crate) fn patch(movie: &[u8]) -> Option<Vec<u8>> {
    if std::env::var_os("PARAGON_COOP_JOIN").is_some() {
        return None;
    }
    let first = swf::find_instance(movie, "ResumeButton")?;
    let second = swf::find_instance(movie, "NewGameButton")?;
    let quit = swf::find_instance(movie, "QuitButton")?;
    if first.sprite != second.sprite || first.sprite != quit.sprite || first.character != second.character {
        return None;
    }
    let spacing = second.y.checked_sub(first.y)?.max(1);
    let mut placements = Vec::new();
    let mut wire = Vec::new();
    for (i, &name) in ROWS.iter().enumerate() {
        let y = if i == 0 {
            first.y.checked_sub(spacing)?
        } else {
            quit.y.checked_sub(spacing.checked_mul((ROWS.len() - 1 - i) as i32)?)?
        };
        placements.push(Placement {
            name: name.into(),
            character: first.character,
            depth: first.deepest.checked_add(1 + i as u16)?,
            x: first.x,
            y,
        });
        // StartMenu.ms_StartMenuButtons[name].SetButtonAction(function () {
        //     _root.paragonChoice = name;
        // });
        wire.extend(join(&[
            function(&join(&[
                root(),
                push(&[Value::text("paragonChoice"), Value::text(name)]),
                do_op(Op::SetMember),
            ])),
            push(&[Value::Integer(1), Value::text("StartMenu")]),
            do_op(Op::GetVariable),
            push(&[Value::text("ms_StartMenuButtons")]),
            do_op(Op::GetMember),
            push(&[Value::text(name)]),
            do_op(Op::GetMember),
            push(&[Value::text("SetButtonAction")]),
            do_op(Op::CallMethod),
            do_op(Op::Pop),
        ]));
    }
    let placed = swf::place_in_sprite(movie, first.sprite, &placements)?;
    swf::append_do_action(
        &placed,
        &join(&[
            root(),
            push(&[Value::text("paragonWireButtons")]),
            function(&wire),
            do_op(Op::SetMember),
        ]),
    )
}

use crate::save::savegame::{
    LoadedGame,
    loading::{LoadOutcome, LoadTracker, dispatch_load_tracked},
};
use paragon_coop::{
    LobbyReservation,
    launch::lobby::{Campaign, Room, campaigns, room_name, selected_campaign},
};
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Page {
    #[default]
    Main,
    Multiplayer,
    Saves,
    ConfirmHost,
    Browse,
    ConfirmJoin,
    Waiting,
    Error,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Task {
    Search,
    Host,
    Join,
    Pair,
}

struct Helper {
    task: Task,
    reservation: Option<LobbyReservation>,
    child: Child,
    lines: Mutex<mpsc::Receiver<String>>,
    started: Instant,
    committed: bool,
}

impl Helper {
    fn start(task: Task, args: &[&str]) -> io::Result<Self> {
        let stem = match task {
            Task::Search | Task::Join => "companion-join",
            Task::Pair | Task::Host => "companion-host",
        };
        let executable = std::env::current_exe()?.with_file_name(format!("{stem}{}", std::env::consts::EXE_SUFFIX));
        let mut command = Command::new(executable);
        paragon_coop::launch::prepare_title_launcher(&mut command);
        let reservation = if task == Task::Host {
            let reservation = LobbyReservation::reserve()?;
            command.env("PARAGON_COOP_HOST", reservation.code());
            Some(reservation)
        } else {
            None
        };
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        if task == Task::Pair {
            command.stdout(Stdio::null());
        }
        let mut child = command.spawn()?;
        let out = child.stdout.take();
        let (tx, rx) = mpsc::sync_channel(144);
        std::thread::spawn(move || {
            let Some(out) = out else {
                return;
            };
            for line in BufReader::new(out.take(32768)).lines().take(144).map_while(Result::ok) {
                if line.len() > 160 || tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            task,
            reservation,
            child,
            lines: Mutex::new(rx),
            started: Instant::now(),
            committed: task == Task::Pair,
        })
    }
}
impl Drop for Helper {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

// The title movie stops ticking during a normal load. Keep the helper and the
// reserved game port alive until that exact load finishes or is superseded.
#[derive(Resource)]
struct Opening {
    // None only while the normal load dialog awaits an add-in decision.
    request: Option<u64>,
    name: String,
    channel: String,
    helper: Helper,
}

fn awaiting_add_ins(world: &World, name: &str) -> bool {
    world
        .get_resource::<paragon_core::gui::Interface>()
        .is_some_and(|ui| ui.add_in_load.pending_save.as_deref() == Some(name))
}

// Only an explicit retry from the native add-in dialog may resume this launch.
// The dispatcher and the lobby must agree on both the request ID and slot.
pub(crate) fn resume_opening(world: &mut World, id: u64) {
    if let Some(opening) = world.get_resource::<Opening>()
        && opening.request.is_none()
        && matches!(load_outcome(world, id, &opening.name), Some(LoadOutcome::Queued))
    {
        world.resource_mut::<Opening>().request = Some(id);
    }
}

fn load_outcome<'a>(world: &'a World, id: u64, name: &str) -> Option<&'a LoadOutcome> {
    world
        .get_resource::<LoadTracker>()?
        .latest()
        .filter(|r| r.request_id == id && r.save == name)
        .map(|r| &r.outcome)
}

pub(super) fn finish_opening(world: &mut World) {
    let Some(opening) = world.get_resource::<Opening>() else {
        return;
    };
    let Some(id) = opening.request else {
        if !awaiting_add_ins(world, &opening.name) {
            world.remove_resource::<Opening>();
        }
        return;
    };
    match load_outcome(world, id, &opening.name) {
        Some(LoadOutcome::Queued | LoadOutcome::InProgress) => return,
        Some(LoadOutcome::Loaded) if !super::returned_to_menu(world) => {
            if !super::in_play(world) {
                return;
            }
        }
        _ => {
            world.remove_resource::<Opening>();
            return;
        }
    }

    if let Some(session) = world.remove_resource::<Opening>().and_then(|o| o.activate(world)) {
        world.insert_resource(session);
    } else {
        super::caption(world, "Solo", "Could not open lobby");
        eprintln!("Multiplayer: could not open lobby after loading");
    }
}

impl Opening {
    // Share precisely the bytes the native loader accepted. Never reopen the
    // slot from disk, where another save may have replaced it in the meantime.
    fn activate(mut self, world: &World) -> Option<super::Hosting> {
        let raw = world
            .get_resource::<LoadedGame>()
            .filter(|g| g.name == self.name)?
            .raw
            .as_ref()?;
        if self.helper.child.try_wait().ok()?.is_some() {
            return None;
        }
        let host = self.helper.reservation.take()?.start(raw.bytes.to_vec()).ok()?;
        let mut session = super::Hosting::new(host);
        session.room = Some(Room::connect(&self.channel)?);
        // The helper now exits when the room closes, including on return to title.
        self.helper.committed = true;
        Some(session)
    }
}

#[derive(Default)]
pub(crate) struct Menu {
    page: Page,
    visible: Vec<String>,
    simulated: u8,
    leaving: bool,
    offset: usize,
    filter: String,
    saves: Vec<Campaign>,
    chosen: usize,
    rooms: Vec<(String, String)>,
    online: bool,
    selected: Option<(String, String)>,
    helper: Option<Helper>,
    status: String,
    previous: Vec<String>,
}

impl Menu {
    fn rows(&self) -> Vec<String> {
        let mut rows = vec![String::new(); 10];
        rows[9] = "Back".into();
        match self.page {
            Page::Main => {}
            Page::Multiplayer => {
                rows[6] = "Host Game".into();
                rows[7] = "Find Game".into();
                rows[8] = "Test on One PC".into();
            }
            Page::Browse | Page::Saves => {
                let browse = self.page == Page::Browse;
                rows[0] = if browse {
                    if self.helper.is_some() {
                        "Finding games...".into()
                    } else if self.online {
                        "Open Lobbies".into()
                    } else {
                        "Local Network".into()
                    }
                } else {
                    "Choose a Save".into()
                };
                rows[1] = if self.filter.is_empty() {
                    "Type to filter".into()
                } else {
                    format!("Search  {}", self.filter)
                };
                let items = self.matches();
                for (i, &item) in items.iter().skip(self.offset).take(PAGE).enumerate() {
                    let text = if browse {
                        &self.rooms[item].0
                    } else {
                        &self.saves[item].label
                    };
                    rows[2 + i] = text.chars().take(22).collect();
                }
                if items.is_empty() && self.helper.is_none() {
                    rows[3] = if !self.filter.is_empty() {
                        "No matches"
                    } else if browse {
                        "No open lobbies"
                    } else {
                        "No saves found"
                    }
                    .into();
                }
                if items.len() > PAGE {
                    rows[7] = format!("Next  {}/{}", self.offset / PAGE + 1, items.len().div_ceil(PAGE));
                }
                rows[8] = if self.filter.is_empty() {
                    "Refresh"
                } else {
                    "Clear search"
                }
                .into();
            }
            Page::ConfirmHost => {
                rows[2] = "Host Game".into();
                rows[3] = self.saves[self.chosen].label.chars().take(22).collect();
                rows[5] = "Approved guests".into();
                rows[6] = "receive your save".into();
                rows[8] = "Open Lobby".into();
            }
            Page::ConfirmJoin => {
                rows[3] = self.selected.as_ref().unwrap().0.clone();
                rows[5] = "Join only a".into();
                rows[6] = "trusted host".into();
                rows[8] = "Request to Join".into();
            }
            Page::Waiting => {
                rows[4] = self.status.clone();
                if self.status.starts_with("Request ") {
                    rows[5] = "Match with host".into();
                }
                rows[9] = if self.helper.as_ref().is_some_and(|h| h.committed) {
                    String::new()
                } else {
                    "Cancel".into()
                };
            }
            Page::Error => {
                rows[4] = self.status.clone();
                rows[8] = "Try Again".into();
            }
        }
        rows
    }

    fn matches(&self) -> Vec<usize> {
        let matches = |label: &str| label.to_ascii_lowercase().contains(&self.filter.to_ascii_lowercase());
        if self.page == Page::Browse {
            self.rooms
                .iter()
                .enumerate()
                .filter(|(_, r)| matches(&r.0))
                .map(|(i, _)| i)
                .collect()
        } else {
            self.saves
                .iter()
                .enumerate()
                .filter(|(_, s)| matches(&s.label))
                .map(|(i, _)| i)
                .collect()
        }
    }

    fn render(&mut self, gui: &mut Gui) {
        let rows = self.rows();
        let main = self.page == Page::Main;
        let mut labels = vec![if main { "Multiplayer".to_string() } else { String::new() }];
        labels.extend(rows.into_iter().map(|s| if main { String::new() } else { s }));
        if labels == self.previous {
            return;
        }
        for (i, label) in labels.iter().enumerate() {
            if self.previous.get(i) == Some(label) {
                continue;
            }
            let path = format!("{PANEL}.{}", ROWS[i]);
            gui.set_variable(&format!("{path}._visible"), Val::Bool(!label.is_empty()));
            if !label.is_empty() {
                gui.invoke(&path, "SetText", &[Val::String(label.clone())]);
            }
        }
        self.previous = labels;
    }

    fn open(&mut self, gui: &mut Gui) {
        self.visible = ORIGINAL
            .iter()
            .map(|name| format!("{PANEL}.{name}._visible"))
            .filter(|path| gui.get_variable(path) == Val::Bool(true))
            .collect();
        for path in &self.visible {
            gui.set_variable(path, Val::Bool(false));
        }
        self.page = Page::Multiplayer;
    }

    fn back(&mut self, gui: &mut Gui) {
        if self.helper.as_ref().is_some_and(|h| h.committed) {
            return;
        }
        self.helper = None;
        self.page = match self.page {
            Page::Multiplayer => {
                for path in self.visible.drain(..) {
                    gui.set_variable(&path, Val::Bool(true));
                }
                Page::Main
            }
            Page::ConfirmJoin => Page::Browse,
            Page::ConfirmHost => Page::Saves,
            Page::Waiting | Page::Error if self.selected.is_some() => Page::Browse,
            _ => Page::Multiplayer,
        };
    }

    fn start(&mut self, task: Task, args: &[&str]) {
        self.helper = None;
        match Helper::start(task, args) {
            Ok(helper) => {
                self.helper = Some(helper);
                if task != Task::Search {
                    self.status = if task == Task::Host {
                        "Opening lobby..."
                    } else {
                        "Connecting..."
                    }
                    .into();
                    self.page = Page::Waiting;
                }
                if task == Task::Pair {
                    self.leaving = true;
                }
            }
            Err(e) if task == Task::Host && e.kind() == io::ErrorKind::AddrInUse => self.error("Lobby already in use"),
            Err(_) => self.error("Check game files"),
        }
    }

    fn error(&mut self, text: &str) {
        eprintln!("Multiplayer: {text}");
        self.helper = None;
        self.status = text.into();
        self.page = Page::Error;
    }

    fn refresh(&mut self) {
        self.offset = 0;
        self.selected = None;
        if self.page == Page::Browse {
            self.rooms.clear();
            self.online = false;
            self.start(Task::Search, &["--lobbies"]);
        } else {
            self.saves = campaigns().unwrap_or_default();
        }
    }

    fn begin_host(&mut self, gui: &mut Gui, world: &mut World, channel: &str) {
        let Ok(name) = selected_campaign(&self.saves[self.chosen]) else {
            return self.error("Select save again");
        };
        if world.get_resource::<LoadTracker>().is_some_and(LoadTracker::is_pending) {
            return self.error("Load in progress");
        }
        let request = dispatch_load_tracked(world, name.clone(), false);
        if request.is_none() && !awaiting_add_ins(world, &name) {
            return self.error("Cannot load save");
        }
        let Some(helper) = self.helper.take() else { return };
        world.insert_resource(Opening {
            request,
            name,
            channel: channel.to_owned(),
            helper,
        });
        for path in self.visible.drain(..) {
            gui.set_variable(&path, Val::Bool(true));
        }
        self.page = Page::Main;
        self.render(gui);
    }

    fn poll(&mut self, gui: &mut Gui, world: &mut World) {
        while let Some(helper) = self.helper.as_mut() {
            let task = helper.task;
            let timeout = if task == Task::Search { 10 } else { 100 };
            let received = helper.lines.lock().unwrap().try_recv();
            let line = match received {
                Ok(line) => line,
                Err(mpsc::TryRecvError::Empty) if helper.started.elapsed() < Duration::from_secs(timeout) => break,
                Err(_) => {
                    self.error(match task {
                        Task::Search => "Search unavailable",
                        Task::Host => "Cannot open lobby",
                        _ => "Unable to join",
                    });
                    return;
                }
            };
            match (task, line.as_str()) {
                (Task::Search, "INTERNET") => self.online = true,
                (Task::Search, "LAN") => self.online = false,
                (Task::Search, "DONE") => {
                    self.rooms.sort_unstable();
                    self.rooms.dedup();
                    self.helper = None;
                    return;
                }
                (Task::Search, line) => {
                    if let Some(id) = line.strip_prefix("ROOM ")
                        && let Some(label) = room_name(id)
                        && self.rooms.len() < 128
                    {
                        self.rooms.push((label, id.to_owned()));
                    }
                }
                (Task::Join, line) if line.starts_with("REQUEST ") => {
                    if let Ok(number @ 1000..=9999) = line[8..].parse::<u16>() {
                        self.status = format!("Request {number}");
                    }
                }
                (Task::Host, line) => {
                    if let Some(channel) = line.strip_prefix("CHANNEL ") {
                        self.begin_host(gui, world, channel);
                    } else {
                        self.error("Check game files");
                    }
                    return;
                }
                (Task::Join, "APPROVED") => {
                    helper.committed = true;
                    self.status = "Loading game...".into();
                }
                (Task::Join, "READY") => {
                    helper.committed = true;
                    self.leaving = true;
                    return;
                }
                _ => {}
            }
        }
    }

    fn press(&mut self, gui: &mut Gui, world: &World, index: usize, screenshot: bool) {
        if index == 9 {
            self.back(gui);
            return;
        }
        match (self.page, index) {
            (Page::Multiplayer, 6 | 7) => {
                self.filter.clear();
                self.page = if index == 6 { Page::Saves } else { Page::Browse };
                self.refresh();
            }
            (Page::Multiplayer, 8) if !screenshot => self.start(Task::Pair, &["--pair"]),
            (Page::Saves | Page::Browse, 2..=6) if self.helper.is_none() => {
                let Some(&item) = self.matches().get(self.offset + index - 2) else {
                    return;
                };
                if self.page == Page::Browse {
                    self.selected = Some(self.rooms[item].clone());
                    self.page = Page::ConfirmJoin;
                } else {
                    self.chosen = item;
                    self.page = Page::ConfirmHost;
                }
            }
            (Page::Saves | Page::Browse, 7) => {
                self.offset = if self.offset + PAGE >= self.matches().len() {
                    0
                } else {
                    self.offset + PAGE
                };
            }
            (Page::Saves | Page::Browse, 1 | 8) if !self.filter.is_empty() => {
                self.filter.clear();
                self.offset = 0;
            }
            (Page::Saves | Page::Browse, 8) => self.refresh(),
            (Page::ConfirmHost, 8) if !screenshot || test_host() => {
                if std::env::var_os("PARAGON_COOP_SCRATCH").is_some() {
                    return self.error("Exit test game first");
                }
                if world
                    .get_resource::<paragon_plugin::ModRegistry>()
                    .is_some_and(|mods| !mods.mods().is_empty())
                {
                    return self.error("Disable mods first");
                }
                self.start(Task::Host, &["--host-in-place"]);
            }
            (Page::ConfirmJoin, 8) if !screenshot => {
                if let Some((_, id)) = self.selected.clone() {
                    self.start(Task::Join, &["--request", &id]);
                }
            }
            (Page::Error, 8) => {
                self.page = if self.selected.is_some() || self.status == "Search unavailable" {
                    Page::Browse
                } else {
                    Page::Saves
                };
                self.refresh();
            }
            _ => {}
        }
    }

    fn keyboard(&mut self, keys: &ButtonInput<KeyCode>) {
        if !matches!(self.page, Page::Saves | Page::Browse)
            || keys.any_pressed([
                KeyCode::ControlLeft,
                KeyCode::ControlRight,
                KeyCode::AltLeft,
                KeyCode::AltRight,
            ])
        {
            return;
        }
        for key in keys.get_just_pressed() {
            if *key == KeyCode::Backspace {
                self.filter.pop();
            } else if self.filter.len() < 12 {
                let key = format!("{key:?}");
                if let Some(letter) = key.strip_prefix("Key").or_else(|| key.strip_prefix("Digit"))
                    && letter.len() == 1
                    && letter.as_bytes()[0].is_ascii_alphanumeric()
                {
                    self.filter.push_str(letter);
                } else if key == "Space" && !self.filter.ends_with(' ') && !self.filter.is_empty() {
                    self.filter.push(' ');
                } else {
                    continue;
                }
            }
            self.offset = 0;
        }
    }

    pub(crate) fn update(&mut self, gui: &mut Gui, world: &mut World) {
        if self.leaving
            || world.contains_resource::<super::Hosting>()
            || world.contains_resource::<Opening>()
            || gui.get_variable(&format!("{PANEL}._visible")) != Val::Bool(true)
        {
            return;
        }
        let primary = "StartMenu.ms_StartMenuButtons.MultiplayerButton";
        if !gui.resolves(primary) {
            return;
        }
        if gui.get_variable(&format!("{primary}.paragonReady")) != Val::Bool(true) {
            *self = Self::default();
            gui.invoke("_root", "paragonWireButtons", &[]);
            gui.set_variable(&format!("{primary}.paragonReady"), Val::Bool(true));
            self.render(gui);
        }
        let screenshot = crate::settings::Settings::in_world(world).startup.screenshot.is_some();
        if screenshot && let Ok(test) = std::env::var("PARAGON_COOP_TEST_TITLE") {
            if self.simulated == 0
                && (matches!(test.as_str(), "1" | "browse" | "saves" | "filter") || test_host())
                && matches!(gui.get_variable("StartMenu.ms_StartMenuButtons.QuitButton._alpha"), Val::Number(v) if v>=98.0)
            {
                self.simulated = 1;
                gui.invoke(primary, "SimulateButtonPush", &[]);
            } else if self.simulated == 1 && self.page == Page::Multiplayer && test != "1" {
                self.simulated = 2;
                let i = if test == "saves" || test_host() { 6 } else { 7 };
                gui.invoke(&format!("{PANEL}.Lobby{i}"), "SimulateButtonPush", &[]);
            } else if self.simulated == 2 && self.page == Page::Saves && test_host() {
                self.simulated = 3;
                gui.invoke(&format!("{PANEL}.Lobby2"), "SimulateButtonPush", &[]);
            } else if self.simulated == 3 && self.page == Page::ConfirmHost && test_host() {
                self.simulated = 4;
                gui.invoke(&format!("{PANEL}.Lobby8"), "SimulateButtonPush", &[]);
            } else if self.simulated == 2 && self.page == Page::Browse && self.helper.is_none() {
                self.simulated = 3;
                if test == "filter"
                    && let Some(room) = self.rooms.first()
                {
                    self.filter = room.0[..2].to_ascii_uppercase();
                }
                eprintln!(
                    "NATIVE lobby browser online={} count={} results={}",
                    self.online,
                    self.rooms.len(),
                    self.matches().len()
                );
            }
        }
        self.poll(gui, world);
        if world.contains_resource::<Opening>() {
            return;
        }
        if self.leaving {
            world.write_message(AppExit::Success);
            return;
        }
        let keys = world.get_resource::<ButtonInput<KeyCode>>();
        if let Some(keys) = keys {
            self.keyboard(keys);
        }
        let choice = match gui.get_variable("_root.paragonChoice") {
            Val::String(s) if !s.is_empty() => {
                gui.set_variable("_root.paragonChoice", Val::String(String::new()));
                Some(s)
            }
            _ => None,
        };
        if self.page == Page::Main {
            if choice.as_deref() == Some("MultiplayerButton") {
                self.open(gui);
                if screenshot {
                    eprintln!("NATIVE multiplayer choices open");
                }
            }
        } else if keys.is_some_and(|k| k.just_pressed(KeyCode::Escape)) {
            self.back(gui);
        } else if let Some(index) = choice
            .as_deref()
            .and_then(|s| ROWS[1..].iter().position(|name| *name == s))
            && !self.rows()[index].is_empty()
        {
            self.press(gui, world, index, screenshot);
        }
        self.render(gui);
        if self.leaving {
            world.write_message(AppExit::Success);
        }
    }
}

// Screenshot automation must use an isolated profile with internet listing disabled.
fn test_host() -> bool {
    std::env::var("PARAGON_COOP_TEST_TITLE").as_deref() == Ok("host")
        && std::env::var("PARAGON_LOBBY_DIRECTORY").is_ok_and(|s| s.trim().is_empty())
        && std::env::var_os("PARAGON_DOCUMENTS").is_some()
        && std::env::var_os("PARAGON_DOCUMENTS") == std::env::var_os("PARAGON_SAVES")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matching_add_in_prompt_can_keep_an_unqueued_lobby_alive() {
        let mut world = World::new();
        let name = "Hero/Slot_1";
        assert!(!awaiting_add_ins(&world, name));
        world.init_resource::<paragon_core::gui::Interface>();
        world
            .resource_mut::<paragon_core::gui::Interface>()
            .add_in_load
            .pending_save = Some(name.into());
        assert!(awaiting_add_ins(&world, name));
        assert!(!awaiting_add_ins(&world, "Other/Slot_1"));
        world.resource_mut::<paragon_core::gui::Interface>().add_in_load.clear();
        assert!(!awaiting_add_ins(&world, name));
    }
    #[test]
    fn only_the_confirmed_load_can_open_the_lobby() {
        let mut world = World::new();
        let name = "Hero/Slot_1";
        world.init_resource::<LoadTracker>();
        let id = world.resource_mut::<LoadTracker>().queue(name.into(), String::new());
        assert_eq!(load_outcome(&world, id, name), Some(&LoadOutcome::Queued));
        world.resource_mut::<LoadTracker>().take_pending();
        assert_eq!(load_outcome(&world, id, name), Some(&LoadOutcome::InProgress));
        world
            .resource_mut::<LoadTracker>()
            .finish(Some(id), LoadOutcome::Loaded);
        assert_eq!(load_outcome(&world, id, name), Some(&LoadOutcome::Loaded));
        assert_eq!(load_outcome(&world, id, "Other/Slot_1"), None);
        world.resource_mut::<LoadTracker>().queue(name.into(), String::new());
        assert_eq!(load_outcome(&world, id, name), None);
    }

    #[test]
    fn search_filters_and_paginates_real_rows_without_exposing_endpoints() {
        let mut menu = Menu {
            page: Page::Browse,
            online: true,
            ..default()
        };
        menu.rooms = (0..12).map(|i| (format!("Raven {i:04}"), format!("id{i}"))).collect();
        assert_eq!(menu.rows()[2], "Raven 0000");
        assert_eq!(menu.rows()[7], "Next  1/3");
        menu.offset = 10;
        assert_eq!(menu.rows()[3], "Raven 0011");
        assert!(menu.rows()[4].is_empty());
        let mut keys = ButtonInput::default();
        keys.press(KeyCode::KeyV);
        menu.keyboard(&keys);
        assert_eq!(menu.offset, 0);
        assert_eq!(menu.matches().len(), 12);
        menu.filter = "0011".into();
        assert_eq!(menu.matches(), [11]);
        assert_eq!(menu.rows()[2], "Raven 0011");
        menu.filter = "FOX".into();
        assert_eq!(menu.rows()[3], "No matches");
        assert!(menu.matches().is_empty());
        assert_eq!(menu.rows()[8], "Clear search");
    }
}
