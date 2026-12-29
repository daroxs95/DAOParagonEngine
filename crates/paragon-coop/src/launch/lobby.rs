//! Public lobbies advertise only a temporary endpoint. The game and its own
//! launcher use a separate authenticated loopback channel for host decisions.
use super::{err, slots};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(feature = "internet")]
use std::time::Instant;

pub fn room_name(id: &str) -> Option<String> {
    if id.len() != 44
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return None;
    }
    const NAMES: [&str; 16] = [
        "Raven", "Falcon", "Bear", "Griffon", "Wolf", "Heron", "Lynx", "Stag", "Otter", "Hawk", "Hound", "Owl", "Fox",
        "Badger", "Drake", "Lion",
    ];
    // A readable label for this session, independent of the player's account or save.
    let number = id
        .bytes()
        .fold(0u32, |n, b| n.wrapping_mul(31).wrapping_add(u32::from(b)));
    Some(format!("{} {:04}", NAMES[number as usize % 16], (number / 16) % 10000))
}

#[derive(Clone, Debug)]
pub struct Campaign {
    pub label: String,
    pub index: usize,
    pub fingerprint: String,
}

fn campaign_slots() -> io::Result<Vec<super::Slot>> {
    let root = paragon_assets::profile_folder().ok_or_else(|| err("Missing game profile"))?;
    slots(&root)
}

pub fn campaigns() -> io::Result<Vec<Campaign>> {
    Ok(campaign_slots()?
        .into_iter()
        .enumerate()
        .map(|(index, slot)| describe(index, &slot))
        .collect())
}

/// Resolve the confirmed selection against the current profile before sharing a save.
pub fn selected_campaign(campaign: &Campaign) -> io::Result<String> {
    selected_name(campaign, &campaign_slots()?)
}

fn selected_name(campaign: &Campaign, saves: &[super::Slot]) -> io::Result<String> {
    saves
        .get(campaign.index)
        .filter(|s| campaign.fingerprint == describe(campaign.index, s).fingerprint)
        .map(|s| s.name.clone())
        .ok_or_else(|| err("Saves changed. Select again."))
}

fn describe(index: usize, slot: &super::Slot) -> Campaign {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    slot.name.hash(&mut hash);
    slot.modified.hash(&mut hash);
    let (hero, save) = slot.name.split_once('/').unwrap_or(("", &slot.name));
    let short = save
        .replace("QuickSave_", "Quick ")
        .replace("AutoSave_", "Auto ")
        .replace("Slot_", "Save ");
    Campaign {
        label: format!("{}  {}", hero.chars().take(10).collect::<String>(), short),
        index,
        fingerprint: format!("{:016x}", hash.finish()),
    }
}

#[cfg(feature = "internet")]
fn signal(text: &str) -> io::Result<()> {
    let mut pipe = io::stdout().lock();
    writeln!(pipe, "{text}")?;
    pipe.flush()
}

// The game never blocks on a lobby request. A channel dies with its Hosting
// resource (including returning to the main menu without closing the process).
#[derive(Default)]
struct State {
    request: u64,
    displayed: bool,
    answer: u8,
    full: bool,
    online: Option<bool>,
    closed: bool,
}
pub struct Room {
    pub name: String,
    state: Arc<Mutex<State>>,
}

impl Room {
    pub fn connect(spec: &str) -> Option<Self> {
        let (port, rest) = spec.split_once(':')?;
        let (key, id) = rest.split_once(':')?;
        let port = port.parse::<u16>().ok().filter(|&p| p >= 1024)?;
        let name = room_name(id)?;
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let key = key.to_owned();
        let state = Arc::new(Mutex::new(State::default()));
        let link = state.clone();
        std::thread::Builder::new()
            .spawn(move || {
                let _ = exchange(port, &key, &link);
                link.lock().unwrap().closed = true;
            })
            .ok()?;
        Some(Self { name, state })
    }
    pub fn closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    pub fn awaiting_approval(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.request != 0 && state.displayed && state.answer == 0 && !state.closed
    }

    pub fn update(&self, full: bool, accept: bool, decline: bool) -> String {
        let mut state = self.state.lock().unwrap();
        state.full = full;
        if state.closed {
            return "Lobby closed".into();
        }
        if state.request != 0 && !full {
            if state.displayed && state.answer == 0 {
                state.answer = if decline {
                    2
                } else if accept {
                    1
                } else {
                    0
                };
            }
            state.displayed = true;
            return match state.answer {
                1 => "Joining...".into(),
                2 => "Request declined".into(),
                _ => format!("Join {}?  Ctrl+Y Yes  Ctrl+N No", state.request as u16),
            };
        }
        let prefix = match state.online {
            Some(true) => "Lobby",
            Some(false) => "LAN",
            None => "Opening",
        };
        format!("{prefix}  {}", self.name)
    }
}
impl Drop for Room {
    fn drop(&mut self) {
        self.state.lock().unwrap().closed = true;
    }
}

fn channel_timeouts(stream: &TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    stream.set_nodelay(true)
}

fn exchange(port: u16, key: &str, state: &Mutex<State>) -> io::Result<()> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    channel_timeouts(&stream)?;
    stream.write_all(key.as_bytes())?;
    loop {
        let mut message = [0u8; 9];
        stream.read_exact(&mut message)?;
        let request = u64::from_be_bytes(message[..8].try_into().unwrap());
        let reply = {
            let mut s = state.lock().unwrap();
            if s.closed {
                return Ok(());
            }
            s.online = Some(message[8] != 0);
            if s.request != request {
                s.request = request;
                s.answer = 0;
                s.displayed = false;
            }
            [s.answer, u8::from(s.full)]
        };
        stream.write_all(&reply)?;
    }
}

#[cfg(feature = "internet")]
pub(super) fn join_command(mode: &str, id: Option<String>) -> io::Result<()> {
    use super::{discovery, internet::Session};
    if mode == "--lobbies" && id.is_none() {
        let rooms = discovery::browse()?;
        signal(if discovery::browser_online() { "INTERNET" } else { "LAN" })?;
        for id in rooms.into_iter().filter(|id| room_name(id).is_some()).take(128) {
            signal(&format!("ROOM {id}"))?;
        }
        return signal("DONE");
    }
    let id = id
        .filter(|id| mode == "--join-in-place" && room_name(id).is_some())
        .ok_or_else(|| err("Invalid room"))?;
    use std::io::IsTerminal;
    if io::stdin().is_terminal() || io::stdout().is_terminal() {
        return Err(err("Join from the game menu"));
    }
    let show = |number| {
        let _ = signal(&format!("REQUEST {number}"));
    };
    let (_session, invite, port) = match discovery::lan_address(&id) {
        Some(ip) => Session::request_lan(&id, ip, show)?,
        None => Session::request(&id, show)?,
    };
    // Only the parent game receives this local, one-use invitation. Its stdin pipe
    // keeps the bridge alive until it cancels, goes back to the menu or exits.
    signal(&format!("APPROVED {port} {}", invite.code()))?;
    io::stdin().read(&mut [0]).map(|_| ())
}

#[cfg(feature = "internet")]
fn local_invite(code: &str) -> io::Result<super::Invite> {
    let invite = super::Invite::parse(code)?;
    if invite.ip != Ipv4Addr::LOCALHOST {
        return Err(err("Expected a local host game"));
    }
    Ok(invite)
}

/// The title already owns the game and its save. Only publish the listing once
/// that game authenticates over the channel sent down its private stdout pipe.
#[cfg(feature = "internet")]
pub(super) fn host_command() -> io::Result<()> {
    use super::{Invite, internet::Session};
    use std::io::IsTerminal;
    use std::net::TcpListener;
    use subtle::ConstantTimeEq;

    if io::stdin().is_terminal() || io::stdout().is_terminal() {
        return Err(err("Open a lobby from the game menu"));
    }
    let code = std::env::var("PARAGON_COOP_HOST").map_err(|_| err("Missing host game"))?;
    let invite = local_invite(&code)?;
    let local = Ipv4Addr::LOCALHOST;
    let listener = TcpListener::bind((local, 0))?;
    listener.set_nonblocking(true)?;
    let channel_key = Invite::new(local)?.key;
    let pending = Arc::new(Mutex::new(None));
    let approve = approver(pending.clone());
    let (session, id) = Session::lobby(&invite, approve)?;
    signal(&format!("CHANNEL {}:{channel_key}:{id}", listener.local_addr()?.port()))?;
    let start = Instant::now();
    loop {
        if start.elapsed() > Duration::from_secs(180) {
            return Ok(());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(1)))?;
                let mut key = [0u8; 64];
                if stream.read_exact(&mut key).is_err() || !bool::from(key.ct_eq(channel_key.as_bytes())) {
                    continue;
                }
                channel_timeouts(&stream)?;
                let listing = super::discovery::Listing::start(&id, session.online_ready())?;
                let result = serve_game(&mut stream, listing, pending.clone());
                if let Some((_, tx)) = pending.lock().unwrap().take() {
                    let _ = tx.send(false);
                }
                return result;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(feature = "internet")]
type Approval = Arc<Mutex<Option<(u64, std::sync::mpsc::SyncSender<bool>)>>>;

#[cfg(feature = "internet")]
fn approver(pending: Approval) -> Arc<dyn Fn(u16) -> bool + Send + Sync> {
    Arc::new(move |number| {
        let mut bytes = [0u8; 8];
        if getrandom::fill(&mut bytes).is_err() {
            return false;
        }
        bytes[6..].copy_from_slice(&number.to_be_bytes());
        let request = u64::from_be_bytes(bytes);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        {
            let mut slot = pending.lock().unwrap();
            if slot.is_some() {
                return false;
            }
            *slot = Some((request, tx));
        }
        let accepted = rx.recv_timeout(Duration::from_secs(40)).unwrap_or(false);
        let mut slot = pending.lock().unwrap();
        if slot.as_ref().is_some_and(|p| p.0 == request) {
            *slot = None;
        }
        accepted
    })
}

#[cfg(feature = "internet")]
fn serve_game(stream: &mut TcpStream, listing: super::discovery::Listing, pending: Approval) -> io::Result<()> {
    loop {
        let request = pending.lock().unwrap().as_ref().map_or(0, |p| p.0);
        let mut msg = [0u8; 9];
        msg[..8].copy_from_slice(&request.to_be_bytes());
        msg[8] = u8::from(listing.online());
        stream.write_all(&msg)?;
        let mut reply = [0u8; 2];
        if stream.read_exact(&mut reply).is_err() {
            return Ok(());
        }
        let full = reply[1] != 0;
        if request != 0 && (reply[0] != 0 || full) {
            let mut slot = pending.lock().unwrap();
            if slot.as_ref().is_some_and(|p| p.0 == request)
                && let Some((_, tx)) = slot.take()
            {
                let yes = !full && reply[0] == 1;
                let _ = tx.send(yes);
            }
        }
        listing.set_open(!full);
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_campaign_requires_the_same_slot_and_modification_time() {
        let mut saves = [super::super::Slot {
            name: "Warden/Slot_1".into(),
            path: Default::default(),
            modified: std::time::SystemTime::UNIX_EPOCH,
        }];
        let choice = describe(0, &saves[0]);
        assert_eq!(selected_name(&choice, &saves).unwrap(), "Warden/Slot_1");
        assert!(selected_name(&choice, &[]).is_err());
        saves[0].name = "Warden/Slot_2".into();
        assert!(selected_name(&choice, &saves).is_err());
        saves[0].name = "Warden/Slot_1".into();
        saves[0].modified += Duration::from_secs(1);
        assert!(selected_name(&choice, &saves).is_err());
    }

    #[cfg(feature = "internet")]
    #[test]
    fn in_place_host_accepts_only_the_game_on_loopback() {
        let key = "a".repeat(64);
        assert!(local_invite(&format!("DAO2:127.0.0.1:{key}")).is_ok());
        assert!(local_invite(&format!("DAO2:100.64.0.1:{key}")).is_err());
        assert!(local_invite("DAO2:127.0.0.1:bad").is_err());
    }

    #[test]
    fn room_authenticates_and_detects_a_closed_helper() -> io::Result<()> {
        use std::{net::TcpListener, thread, time::Instant};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let key = "a".repeat(64);
        let id = "b".repeat(44);
        assert!(Room::connect(&format!("0:{key}:{id}")).is_none());
        assert!(Room::connect(&format!("{port}:invalid:{id}")).is_none());
        assert!(Room::connect(&format!("{port}:{key}:invalid")).is_none());
        let room = Room::connect(&format!("{port}:{key}:{id}")).unwrap();
        let start = Instant::now();
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(pair) => break pair,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && start.elapsed() < Duration::from_secs(4) => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(e),
            }
        };
        stream.set_nonblocking(false)?;
        channel_timeouts(&stream)?;
        let mut received = [0; 64];
        stream.read_exact(&mut received)?;
        assert_eq!(received.as_slice(), key.as_bytes());
        assert!(!room.closed());
        drop(stream);
        let start = Instant::now();
        while !room.closed() {
            assert!(start.elapsed() < Duration::from_secs(4));
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    #[test]
    fn label_is_short_and_does_not_render_remote_text() {
        let one = room_name(&"a".repeat(44)).unwrap();
        assert!(one.len() <= 12 && one.ends_with(|c: char| c.is_ascii_digit()));
        assert_ne!(one, room_name(&"b".repeat(44)).unwrap());
        for invalid in ["", "C:\\", "DAO3:", &"<".repeat(44), &"a".repeat(45)] {
            assert!(room_name(invalid).is_none());
        }
    }
    #[test]
    fn full_and_no_request_never_authorize_a_guest() {
        let room = Room {
            name: "Raven 0012".into(),
            state: Arc::default(),
        };
        room.update(false, true, false);
        assert_eq!(room.state.lock().unwrap().answer, 0);
        room.state.lock().unwrap().request = 2345;
        room.update(true, true, false);
        assert_eq!(room.state.lock().unwrap().answer, 0);
        assert!(room.update(false, true, false).contains("2345"));
        assert_eq!(room.state.lock().unwrap().answer, 0);
        room.update(false, true, true);
        assert_eq!(room.state.lock().unwrap().answer, 2);
    }

    #[cfg(feature = "internet")]
    #[test]
    #[ignore = "Registers one ephemeral lobby in the configured online directory, using synthetic data only"]
    fn directory_and_in_game_approval_round_trip() -> io::Result<()> {
        use super::super::{Invite, discovery, internet::Session};
        use crate::{Client, Host};
        use std::{net::TcpListener, sync::mpsc, thread};
        let ip = Ipv4Addr::LOCALHOST;
        let invite = Invite::new(ip)?;
        let mut payload = b"GFF V4.0PC  SAVEV1.1".to_vec();
        payload.resize(8192, 42);
        let host = Host::start(invite.clone(), payload.clone())?;
        let pending: Approval = Arc::default();
        let (endpoint, id) = Session::lobby(&invite, approver(pending.clone()))?;
        assert!(endpoint.online_ready());
        let listening = TcpListener::bind((ip, 0))?;
        let port = listening.local_addr()?.port();
        let listing = discovery::Listing::start(&id, true)?;
        assert!(listing.online());
        let room = Room {
            name: room_name(&id).unwrap(),
            state: Arc::default(),
        };
        let link = room.state.clone();
        let game = thread::spawn(move || exchange(port, "private", &link));
        let (mut stream, _) = listening.accept()?;
        channel_timeouts(&stream)?;
        let mut key = [0; 7];
        stream.read_exact(&mut key)?;
        assert_eq!(&key, b"private");
        let monitor = thread::spawn(move || serve_game(&mut stream, listing, pending));
        let visible = || -> io::Result<bool> {
            let ids = discovery::browse()?;
            assert!(discovery::browser_online());
            Ok(ids.contains(&id))
        };
        assert!(visible()?);
        if std::env::var_os("PARAGON_LOBBY_CAPTURE").is_some() {
            thread::sleep(Duration::from_secs(26));
        }
        let mut peers = Vec::new();
        for player in 2..=4 {
            let (tx, rx) = mpsc::channel();
            let target = id.clone();
            let guest = thread::spawn(move || {
                Session::request(&target, |code| {
                    let _ = tx.send(code);
                })
            });
            let number = rx
                .recv_timeout(Duration::from_secs(45))
                .expect("Guest did not reach test lobby");
            let start = Instant::now();
            while !room.update(host.full(), false, false).contains(&number.to_string()) {
                assert!(start.elapsed() < Duration::from_secs(4));
                thread::sleep(Duration::from_millis(50));
            }
            assert!(room.awaiting_approval());
            assert!(!host.full());
            room.update(host.full(), true, false);
            let (bridge, auth, local) = guest.join().unwrap()?;
            let (client, _, save) = Client::open(&auth, ip, local)?;
            assert_eq!(client.player_number(), player);
            assert_eq!(save, payload);
            peers.push((client, bridge));
            assert_eq!(host.full(), player == 4);
            room.update(host.full(), false, false);
            if !host.full() {
                assert!(visible()?);
            }
        }
        // The helper polls its game every 200 ms. A concurrent LAN or directory
        // response can still reflect the previous capacity during that interval.
        let await_visibility = |expected| -> io::Result<()> {
            let start = Instant::now();
            while visible()? != expected {
                assert!(start.elapsed() < Duration::from_secs(8), "expected visible={expected}");
            }
            Ok(())
        };
        await_visibility(false)?;
        drop(peers.pop());
        let start = Instant::now();
        while host.full() {
            assert!(start.elapsed() < Duration::from_secs(8));
            thread::sleep(Duration::from_millis(20));
        }
        assert!(host.connected());
        room.update(host.full(), false, false);
        await_visibility(true)?;
        drop(peers);
        drop(room);
        game.join().unwrap()?;
        let _ = monitor.join().unwrap();
        assert!(!visible()?);
        Ok(())
    }
}
