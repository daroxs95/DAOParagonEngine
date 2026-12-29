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
pub(crate) mod guest;
mod panel;
use panel::{ROWS as PAGE, Screen};

fn root() -> Vec<u8> {
    join(&[push(&[Value::text("_root")]), do_op(Op::GetVariable)])
}

/// Only the entry point belongs on the original title button stack.
pub(crate) fn patch(movie: &[u8]) -> Option<Vec<u8>> {
    if std::env::var_os("PARAGON_COOP_JOIN").is_some() {
        return None;
    }
    let first = swf::find_instance(movie, "ResumeButton")?;
    let second = swf::find_instance(movie, "NewGameButton")?;
    if first.sprite != second.sprite || first.character != second.character {
        return None;
    }
    let placement = Placement {
        name: "MultiplayerButton".into(),
        character: first.character,
        depth: first.deepest.checked_add(1)?,
        x: first.x,
        y: first.y.checked_sub(second.y.checked_sub(first.y)?.max(1))?,
    };
    let placed = swf::place_in_sprite(movie, first.sprite, &[placement])?;
    let action = join(&[
        function(&join(&[
            root(),
            push(&[Value::text("paragonChoice"), Value::text("MultiplayerButton")]),
            do_op(Op::SetMember),
        ])),
        push(&[Value::Integer(1), Value::text("StartMenu")]),
        do_op(Op::GetVariable),
        push(&[Value::text("ms_StartMenuButtons")]),
        do_op(Op::GetMember),
        push(&[Value::text("MultiplayerButton")]),
        do_op(Op::GetMember),
        push(&[Value::text("SetButtonAction")]),
        do_op(Op::CallMethod),
        do_op(Op::Pop),
    ]);
    panel::wire(&swf::append_do_action(
        &placed,
        &join(&[
            root(),
            push(&[Value::text("paragonWireButtons")]),
            function(&action),
            do_op(Op::SetMember),
        ]),
    )?)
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
    Saves,
    Browse,
    Pair,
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

enum Report {
    Status(String),
    Downloaded(Box<guest::Incoming>),
}

enum Launch {
    Host(String),
    Guest(Box<guest::Incoming>),
}

struct Helper {
    task: Task,
    reservation: Option<LobbyReservation>,
    child: Child,
    lines: Mutex<mpsc::Receiver<Report>>,
    downloading: bool,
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
            .stdin(if task == Task::Join {
                Stdio::piped()
            } else {
                Stdio::null()
            })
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
                if line.len() > 160 {
                    break;
                }
                if task == Task::Join
                    && let Some(channel) = line.strip_prefix("APPROVED ")
                {
                    if tx.send(Report::Status("APPROVED".into())).is_ok() {
                        match guest::Incoming::receive(channel) {
                            Ok(incoming) => {
                                let _ = tx.send(Report::Downloaded(Box::new(incoming)));
                            }
                            Err(e) => eprintln!("Multiplayer: cannot receive guest save: {e}"),
                        }
                    }
                    break;
                }
                if tx.send(Report::Status(line)).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            task,
            reservation,
            child,
            lines: Mutex::new(rx),
            downloading: false,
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
    chosen: Option<usize>,
    details: String,
    tab: usize,
    rooms: Vec<(String, String)>,
    online: bool,
    helper: Option<Helper>,
    status: String,
    previous: Option<Screen>,
}

impl Menu {
    fn screen(&self) -> Screen {
        let mut s = Screen {
            tab: self.tab,
            back: "Back".into(),
            ..default()
        };
        match self.page {
            Page::Main => {}
            Page::Saves | Page::Browse => {
                let browse = self.page == Page::Browse;
                let found = self.matches();
                s.list = true;
                s.busy = self.helper.is_some();
                s.filter = self.filter.clone();
                s.page = self.offset / PAGE;
                s.pages = found.len().div_ceil(PAGE);
                for &item in found.iter().skip(self.offset).take(PAGE) {
                    if self.chosen == Some(item) {
                        s.selected = Some(s.rows.len());
                    }
                    s.rows.push(if browse {
                        (self.rooms[item].0.clone(), "Up to 4 players".into())
                    } else {
                        let label = &self.saves[item].label;
                        let (hero, save) = label.rsplit_once("  ").unwrap_or((label, ""));
                        (
                            hero.into(),
                            save.replace("Quick ", "Quicksave ").replace("Auto ", "Autosave "),
                        )
                    });
                }
                let selected = s.selected.and_then(|i| s.rows.get(i));
                if s.rows.is_empty() {
                    s.empty = if s.busy {
                        "Searching for games..."
                    } else if !self.filter.is_empty() {
                        "No matches"
                    } else if browse {
                        "No open lobbies"
                    } else {
                        "No saves found"
                    }
                    .into();
                }
                if browse {
                    s.headline = selected.map_or("Find Game", |row| &row.0).into();
                    s.detail = if s.busy {
                        "Looking for open lobbies..."
                    } else if !self.online {
                        "Only local network games are available. Check your internet connection and lobby settings."
                    } else if selected.is_none() {
                        "Select a lobby to see its details."
                    } else {
                        "Compare the four digits on your screen with the host before they accept."
                    }
                    .into();
                    s.note =
                        "Join someone you trust. Both players need the same game version and downloadable content."
                            .into();
                    if selected.is_some() {
                        s.action = "Request to Join".into();
                    }
                } else {
                    if let Some((hero, slot)) = selected {
                        s.headline = hero.clone();
                        s.detail = if self.details.is_empty() {
                            slot.clone()
                        } else {
                            format!("{slot}\n{}", self.details)
                        };
                        s.action = "Open Lobby".into();
                    } else {
                        s.headline = "Host Game".into();
                        s.detail = "Choose a save with at least one companion in your party.".into();
                    }
                    s.note="Your game will be listed publicly. A guest receives a copy of this save only after you approve their request.".into();
                }
            }
            Page::Pair => {
                s.headline = "Test on One PC".into();
                s.detail = "Open two game windows using temporary copies of your most recent save.".into();
                s.note="Use this mode to try both players’ controls. Your campaign stays unchanged and test progress is discarded when you quit.".into();
                s.action = "Start Test".into();
            }
            Page::Waiting => {
                s.busy = true;
                s.headline = self.status.clone();
                if self.status.starts_with("Request ") {
                    s.detail = "Read these four digits to the host so they can approve your request.".into();
                } else if self.helper.as_ref().is_some_and(|h| h.downloading) {
                    s.detail = "Receiving the host's save. Your own campaign stays unchanged.".into();
                }
                s.back = if self.helper.as_ref().is_some_and(|h| h.committed) {
                    String::new()
                } else {
                    "Cancel".into()
                };
            }
            Page::Error => {
                s.headline = self.status.clone();
                s.detail = match self.status.as_str() {
                    "Lobby already in use" => "Close the other hosted game on this PC and try again.",
                    "Cannot load save" | "Select save again" => {
                        "Choose a different save or check the required downloadable content."
                    }
                    "Check game files" => "Keep both companion programs in the same folder as paragon.exe.",
                    "Search unavailable" | "Unable to join" => "Check your connection and refresh the lobby list.",
                    "Could not load game" => {
                        "Check both game versions and required downloadable content, then rejoin the lobby."
                    }
                    "Disable mods first" => "Start the game with Paragon mods disabled before playing multiplayer.",
                    "Exit test game first" => "Close both test windows, then open Multiplayer from your regular game.",
                    _ => "Check your connection and try again.",
                }
                .into();
                s.action = "Try Again".into();
            }
        }
        s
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
        if self.page == Page::Main {
            if self.previous.take().is_some() {
                panel::hide(gui);
            }
            gui.enforce_variable(&format!("{PANEL}.MultiplayerButton._visible"), Val::Bool(true));
            return;
        }
        let next = self.screen();
        if self.previous.as_ref() != Some(&next) {
            panel::draw(gui, &next);
            self.previous = Some(next);
        }
    }

    fn open(&mut self, gui: &mut Gui) {
        self.visible = ORIGINAL
            .iter()
            .chain(std::iter::once(&"MultiplayerButton"))
            .map(|name| format!("{PANEL}.{name}._visible"))
            .filter(|path| gui.get_variable(path) == Val::Bool(true))
            .collect();
        for path in &self.visible {
            gui.set_variable(path, Val::Bool(false));
        }
        self.switch_tab(0);
    }

    fn switch_tab(&mut self, tab: usize) {
        self.helper = None;
        self.tab = tab;
        self.filter.clear();
        self.page = match tab {
            0 => Page::Saves,
            1 => Page::Browse,
            _ => Page::Pair,
        };
        self.refresh();
    }

    fn back(&mut self, gui: &mut Gui) {
        if self.helper.as_ref().is_some_and(|h| h.committed) {
            return;
        }
        self.helper = None;
        if matches!(self.page, Page::Waiting | Page::Error) {
            self.page = match self.tab {
                0 => Page::Saves,
                1 => Page::Browse,
                _ => Page::Pair,
            };
            return;
        }
        for path in self.visible.drain(..) {
            gui.set_variable(&path, Val::Bool(true));
        }
        self.page = Page::Main;
    }

    // Only read the small, optional metadata sidecar for the selected local save.
    // The full save is opened through normal validation when Open Lobby is pressed.
    fn select(&mut self, index: Option<usize>) {
        self.chosen = index;
        self.details.clear();
        if self.page != Page::Saves {
            return;
        }
        let Some(save) = index.and_then(|i| self.saves.get(i)) else {
            return;
        };
        let Ok(name) = selected_campaign(save) else { return };
        let Some(path) = crate::save::savegame::save_path(&name) else {
            return;
        };
        let sidecar = path.with_extension("das.met");
        if !sidecar
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
        {
            return;
        }
        let Some(meta) = std::fs::read(sidecar)
            .ok()
            .and_then(|b| paragon_data::savegame::meta(&b).ok())
        else {
            return;
        };
        let mut lines = Vec::new();
        for text in [&meta.name, &meta.area] {
            if !text.trim().is_empty() {
                lines.push(text.chars().filter(|c| !c.is_control()).take(32).collect::<String>());
            }
        }
        if meta.level > 0 {
            let time = meta.seconds_played.max(0) / 60;
            lines.push(format!("Level {}    /    {}h {:02}m", meta.level, time / 60, time % 60));
        }
        self.details = lines.join("\n");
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
        self.select(None);
        if self.page == Page::Browse {
            self.rooms.clear();
            self.online = false;
            self.start(Task::Search, &["--lobbies"]);
        } else if self.page == Page::Saves {
            self.saves = campaigns().unwrap_or_default();
        }
    }

    fn begin_host(&mut self, gui: &mut Gui, world: &mut World, channel: &str) {
        let Some(name) = self
            .chosen
            .and_then(|i| self.saves.get(i))
            .and_then(|save| selected_campaign(save).ok())
        else {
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
        self.hide_panel(gui);
    }

    fn hide_panel(&mut self, gui: &mut Gui) {
        for path in self.visible.drain(..) {
            gui.set_variable(&path, Val::Bool(true));
        }
        self.page = Page::Main;
        self.render(gui);
    }

    fn begin_guest(&mut self, gui: &mut Gui, world: &mut World, incoming: guest::Incoming) {
        if world.get_resource::<LoadTracker>().is_some_and(LoadTracker::is_pending) {
            return self.error("Load in progress");
        }
        let Some(helper) = self.helper.take() else { return };
        if let Err(e) = incoming.load(world, helper) {
            eprintln!("Multiplayer: cannot load guest save: {e}");
            return self.error("Could not load game");
        }
        self.hide_panel(gui);
    }

    fn poll(&mut self) -> Option<Launch> {
        while let Some(helper) = self.helper.as_mut() {
            let task = helper.task;
            let downloading = helper.downloading;
            let timeout = Duration::from_secs(match task {
                Task::Search => 10,
                Task::Join if downloading => 150,
                _ => 100,
            });
            let received = helper.lines.lock().unwrap().try_recv();
            let line = match received {
                Ok(Report::Status(line)) => line,
                Ok(Report::Downloaded(guest)) if task == Task::Join && downloading => {
                    return Some(Launch::Guest(guest));
                }
                Err(mpsc::TryRecvError::Empty) if helper.started.elapsed() < timeout => break,
                _ => {
                    self.error(match task {
                        Task::Search => "Search unavailable",
                        Task::Host => "Cannot open lobby",
                        Task::Join if downloading => "Could not load game",
                        _ => "Unable to join",
                    });
                    return None;
                }
            };
            match (task, line.as_str()) {
                (Task::Search, "INTERNET") => self.online = true,
                (Task::Search, "LAN") => self.online = false,
                (Task::Search, "DONE") => {
                    self.rooms.sort_unstable();
                    self.rooms.dedup();
                    self.helper = None;
                    return None;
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
                        if test_join().is_some() {
                            eprintln!("NATIVE test request {number}");
                        }
                        self.status = format!("Request {number}");
                    }
                }
                (Task::Host, line) => {
                    if let Some(channel) = line.strip_prefix("CHANNEL ") {
                        return Some(Launch::Host(channel.to_owned()));
                    }
                    self.error("Check game files");
                    return None;
                }
                (Task::Join, "APPROVED") => {
                    helper.downloading = true;
                    helper.started = Instant::now();
                    self.status = "Loading game...".into();
                }
                _ => {}
            }
        }
        None
    }

    fn press(&mut self, gui: &mut Gui, world: &World, button: &str, screenshot: bool) {
        if button == "Back" {
            self.back(gui);
            return;
        }
        if self.page != Page::Waiting
            && let Some(tab) = ["Tab0", "Tab1", "Tab2"].iter().position(|&id| id == button)
        {
            if tab != self.tab || self.page == Page::Error {
                self.switch_tab(tab);
            }
            return;
        }
        if matches!(self.page, Page::Saves | Page::Browse) && self.helper.is_none() {
            if let Some(row) = button
                .strip_prefix("Row")
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|&i| i < PAGE)
            {
                if let Some(&i) = self.matches().get(self.offset + row) {
                    self.select(Some(i));
                }
                return;
            }
            if matches!(button, "Next" | "Previous") {
                let matches = self.matches();
                if button == "Next" && self.offset + PAGE < matches.len() {
                    self.offset += PAGE;
                }
                if button == "Previous" {
                    self.offset = self.offset.saturating_sub(PAGE);
                }
                self.select(None);
                return;
            }
            if button == "Refresh" {
                if self.filter.is_empty() {
                    self.refresh();
                } else {
                    self.filter.clear();
                    self.offset = 0;
                    self.select(None);
                }
                return;
            }
        }
        if button != "Action" || self.screen().action.is_empty() {
            return;
        }
        match self.page {
            Page::Pair if !screenshot => self.start(Task::Pair, &["--pair"]),
            Page::Saves if !screenshot || test_host() => {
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
            Page::Browse if !screenshot || test_join().is_some() => {
                if world
                    .get_resource::<paragon_plugin::ModRegistry>()
                    .is_some_and(|mods| !mods.mods().is_empty())
                {
                    return self.error("Disable mods first");
                }
                if let Some((_, id)) = self.chosen.and_then(|i| self.rooms.get(i)).cloned() {
                    self.start(Task::Join, &["--join-in-place", &id]);
                }
            }
            Page::Error => self.switch_tab(self.tab),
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
            self.select(None);
        }
    }

    pub(crate) fn update(&mut self, gui: &mut Gui, world: &mut World) {
        if self.leaving
            || world.contains_resource::<super::Hosting>()
            || world.contains_resource::<Opening>()
            || guest::root(world).is_some()
            || gui.get_variable(&format!("{PANEL}._visible")) != Val::Bool(true)
        {
            return;
        }
        let primary = "StartMenu.ms_StartMenuButtons.MultiplayerButton";
        if !gui.resolves(primary) {
            return;
        }
        if gui.get_variable(&format!("{primary}.paragonReady")) != Val::Bool(true) {
            // The screenshot harness must not join a second time on return to the title.
            *self = Self {
                simulated: self.simulated,
                ..Self::default()
            };
            gui.invoke("_root", "paragonWireButtons", &[]);
            gui.set_variable(&format!("{primary}.paragonReady"), Val::Bool(true));
            gui.invoke(primary, "SetText", &[Val::String("Multiplayer".into())]);
            panel::create(gui);
            self.render(gui);
        }
        let screenshot = crate::settings::Settings::in_world(world).startup.screenshot.is_some();
        if screenshot && let Ok(test) = std::env::var("PARAGON_COOP_TEST_TITLE") {
            if self.simulated == 0
                && (matches!(test.as_str(), "1" | "browse" | "saves" | "filter" | "pair")
                    || test_host()
                    || test_join().is_some())
                && matches!(gui.get_variable("StartMenu.ms_StartMenuButtons.QuitButton._alpha"), Val::Number(v) if v>=98.0)
            {
                self.simulated = 1;
                gui.invoke(primary, "SimulateButtonPush", &[]);
            } else if self.simulated == 1 && self.page == Page::Saves {
                self.simulated = 2;
                if test == "pair" {
                    gui.invoke(&format!("{}.Tab2", panel::ROOT), "SimulateButtonPush", &[]);
                } else if test_host() || test == "saves" || test == "1" {
                    gui.invoke(&format!("{}.Row0", panel::ROOT), "onRelease", &[]);
                } else {
                    gui.invoke(&format!("{}.Tab1", panel::ROOT), "SimulateButtonPush", &[]);
                }
            } else if self.simulated == 2 && self.page == Page::Saves && self.chosen.is_some() && test_host() {
                self.simulated = 3;
                gui.invoke(&format!("{}.Action", panel::ROOT), "SimulateButtonPush", &[]);
            } else if self.simulated == 2 && self.page == Page::Browse && self.helper.is_none() {
                self.simulated = 3;
                if let Some(id) = test_join()
                    && let Some(index) = self.rooms.iter().position(|(_, room)| room == &id)
                {
                    self.select(Some(index));
                }
                if test == "filter"
                    && let Some(room) = self.rooms.first()
                {
                    self.filter = room.0[..2].to_ascii_uppercase();
                    self.select(Some(0));
                }
                eprintln!(
                    "NATIVE lobby browser online={} count={} results={}",
                    self.online,
                    self.rooms.len(),
                    self.matches().len()
                );
            } else if self.simulated == 3 && self.page == Page::Browse && self.chosen.is_some() && test_join().is_some()
            {
                self.simulated = 4;
                gui.invoke(&format!("{}.Action", panel::ROOT), "SimulateButtonPush", &[]);
            }
        }
        if let Some(launch) = self.poll() {
            match launch {
                Launch::Host(channel) => self.begin_host(gui, world, &channel),
                Launch::Guest(incoming) => self.begin_guest(gui, world, *incoming),
            }
            if self.page == Page::Main {
                return;
            }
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
        } else if let Some(id) = choice {
            self.press(gui, world, &id, screenshot);
        }
        self.render(gui);
        if self.leaving {
            world.write_message(AppExit::Success);
        }
    }
}

// Screenshot automation must use an isolated profile with internet listing disabled.
fn test_host() -> bool {
    std::env::var("PARAGON_COOP_TEST_TITLE").as_deref() == Ok("host") && isolated_test()
}

fn test_join() -> Option<String> {
    let room = std::env::var("PARAGON_COOP_TEST_ROOM").ok()?;
    (std::env::var("PARAGON_COOP_TEST_TITLE").as_deref() == Ok("join") && isolated_test() && room_name(&room).is_some())
        .then_some(room)
}

fn isolated_test() -> bool {
    std::env::var("PARAGON_LOBBY_DIRECTORY").is_ok_and(|s| s.trim().is_empty())
        && std::env::var_os("PARAGON_DOCUMENTS").is_some()
        && std::env::var_os("PARAGON_DOCUMENTS") == std::env::var_os("PARAGON_SAVES")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_transfer_never_closes_the_title_and_can_be_retried() -> io::Result<()> {
        let (tx, rx) = mpsc::channel();
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--help")
            .stdout(Stdio::null())
            .spawn()?;
        child.wait()?;
        let mut menu = Menu {
            page: Page::Waiting,
            helper: Some(Helper {
                task: Task::Join,
                reservation: None,
                child,
                lines: Mutex::new(rx),
                downloading: false,
                started: Instant::now(),
                committed: false,
            }),
            ..default()
        };
        tx.send(Report::Status("APPROVED".into())).unwrap();
        assert!(menu.poll().is_none());
        assert_eq!(menu.screen().headline, "Loading game...");
        assert_eq!(menu.screen().back, "Cancel");
        drop(tx);
        assert!(menu.poll().is_none());
        assert!(!menu.leaving);
        assert_eq!(menu.screen().headline, "Could not load game");
        assert_eq!(menu.screen().action, "Try Again");
        Ok(())
    }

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
        assert_eq!(menu.screen().rows[0].0, "Raven 0000");
        assert_eq!(menu.screen().pages, 2);
        menu.offset = 6;
        assert_eq!(menu.screen().rows[5].0, "Raven 0011");
        assert!(menu.screen().action.is_empty());
        menu.select(Some(11));
        assert_eq!(menu.screen().action, "Request to Join");
        let mut keys = ButtonInput::default();
        keys.press(KeyCode::KeyV);
        menu.keyboard(&keys);
        assert_eq!(menu.offset, 0);
        assert_eq!(menu.chosen, None);
        assert_eq!(menu.matches().len(), 12);
        menu.filter = "0011".into();
        assert_eq!(menu.matches(), [11]);
        assert_eq!(menu.screen().rows[0].0, "Raven 0011");
        menu.filter = "FOX".into();
        assert_eq!(menu.screen().empty, "No matches");
        assert!(menu.screen().rows.is_empty());
        assert!(menu.screen().action.is_empty());
    }
}
