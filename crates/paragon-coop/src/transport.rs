//! Length-prefixed TCP on localhost or the verified private network. The game's render thread
//! never waits for a socket. Only the host can send saves, and no path is part of the protocol.
use super::{Controls, Input, Invite, PORT, PresentationEvent, Snapshot, private_address};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

pub(crate) const MAGIC: &[u8; 8] = b"DAONAT09";
const SAVE_LIMIT: usize = 64 * 1024 * 1024;
// Includes two bounded lists of world objects and escaped labels in a crowded area.
const SNAP_LIMIT: usize = 384 * 1024;
// Includes a bounded level-up plan. No client strings or arbitrary commands.
const INPUT_LIMIT: usize = 768;
// Do not make a local tap or direction change wait a full world update.
const TICK: Duration = Duration::from_millis(16);
const HEARTBEAT: Duration = Duration::from_millis(250);
const TIMEOUT: Duration = Duration::from_secs(8);
const LOAD_TIMEOUT: Duration = Duration::from_secs(120);
const CHECKPOINT: u8 = 1;
const WORLD: u8 = 2;
const COMPRESSED_WORLD: u8 = 3;
const DELTA: u8 = 4;
const EVENTS: u8 = 5;
// A burst of effects can span several records. A host socket that stops draining
// and a guest that stops rendering each have a separate, finite backlog.
const EVENT_BATCH: usize = 64;
const EVENT_LIMIT: usize = 64 * 1024;
const EVENT_BACKLOG: usize = 1024;
const MAX_IN_FLIGHT: u32 = 6;
const FULL_INTERVAL: u32 = 60;

fn bad(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
fn read_number(s: &mut impl Read) -> io::Result<u32> {
    let mut b = [0; 4];
    s.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}
fn read_vec(s: &mut impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let n = read_number(s)? as usize;
    if n == 0 || n > limit {
        return Err(bad("Message exceeds the session limit"));
    }
    let mut data = vec![0; n];
    s.read_exact(&mut data)?;
    Ok(data)
}
fn write_vec(s: &mut impl Write, data: &[u8], limit: usize) -> io::Result<()> {
    if data.is_empty() || data.len() > limit {
        return Err(bad("Invalid message size"));
    }
    s.write_all(&(data.len() as u32).to_be_bytes())?;
    s.write_all(data)
}
fn save_valid(data: &[u8]) -> bool {
    data.len() >= 32 && data.len() <= SAVE_LIMIT && data.starts_with(b"GFF V4.") && &data[8..16] == b"PC  SAVE"
}
fn packet(s: &mut TcpStream, kind: u8, epoch: u32, data: &[u8]) -> io::Result<()> {
    s.write_all(&[kind])?;
    s.write_all(&epoch.to_be_bytes())?;
    let limit = match kind {
        CHECKPOINT => SAVE_LIMIT,
        EVENTS => EVENT_LIMIT,
        _ => SNAP_LIMIT,
    };
    write_vec(s, data, limit)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    epoch: u32,
    seq: u32,
    received: u32,
    ready: bool,
    input: Input,
}

struct Seat {
    id: u64,
    player: u8,
    state: Arc<Snapshot>,
    mode: ControlMode,
    sent: u32,
    acknowledged: u32,
    ready: bool,
    controls: Controls,
    /// None signals overflow to the writer, which closes only this stream.
    events: Option<Vec<PresentationEvent>>,
    /// Only this prefix has a corresponding snapshot. A heartbeat can repeat the
    /// previous world while the simulation is collecting the next publication.
    published_events: usize,
    writer: Option<thread::Thread>,
    stream: TcpStream,
}

struct Server {
    closed: bool,
    next: u64,
    seats: Vec<Seat>,
    epoch: u32,
    save: Arc<[u8]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlMode {
    Blocked,
    Play(u32),
    // Bit 0 allows a skip for the speaker. Bits 1-32 allow a visible reply or vote.
    Reply(u32, u64),
}

impl ControlMode {
    fn from_snapshot(snapshot: &Snapshot) -> Self {
        if let Some(actor) = snapshot.actor.filter(|_| snapshot.accepts_input()) {
            Self::Play(actor)
        } else if let Some(view) = snapshot.dialogue.as_ref() {
            let allowed = (0..=crate::DialogueView::MAX_REPLIES)
                .filter(|&n| view.accepts((view.generation, n)))
                .fold(0u64, |bits, n| bits | (1 << n));
            Self::Reply(view.generation, allowed)
        } else {
            Self::Blocked
        }
    }

    fn accepts(self, input: Input) -> bool {
        match (self, input.reply) {
            (Self::Play(actor), None) => input.caster.is_none_or(|id| id == actor),
            (Self::Reply(current, allowed), Some((generation, choice))) => {
                current == generation && choice <= crate::DialogueView::MAX_REPLIES && allowed & (1 << choice) != 0
            }
            _ => false,
        }
    }

    fn transition(self, next: Self, controls: &mut Controls) {
        if self == next {
            return;
        }
        if matches!((self, next), (Self::Play(_), Self::Play(_))) {
            // A sequence of portrait clicks can straddle the confirmation of
            // its first selection. Only those clicks survive reassignment.
            controls.retain_selection();
        } else {
            *controls = Controls::default();
        }
    }
}

type Shared = Arc<Mutex<Server>>;

pub struct Host {
    shared: Shared,
}

/// Hold the local game port while the title loads a campaign. No connection
/// is serviced until the engine confirms which save it actually loaded.
pub struct LobbyReservation {
    socket: TcpListener,
    invite: Invite,
}

impl LobbyReservation {
    pub fn reserve() -> io::Result<Self> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT))?;
        let invite = Invite::new(Ipv4Addr::LOCALHOST)?;
        Ok(Self { socket, invite })
    }

    pub fn code(&self) -> String {
        self.invite.code()
    }

    pub fn start(self, save: Vec<u8>) -> io::Result<Host> {
        Host::listen(self.socket, self.invite, save)
    }
}

impl Host {
    pub fn start(invite: Invite, save: Vec<u8>) -> io::Result<Self> {
        let socket = TcpListener::bind((invite.ip, PORT))?;
        Self::listen(socket, invite, save)
    }

    pub(crate) fn listen(socket: TcpListener, invite: Invite, save: Vec<u8>) -> io::Result<Self> {
        if !save_valid(&save) {
            return Err(bad("Expected a Dragon Age PC save under 64 MiB"));
        }
        socket.set_nonblocking(true)?;
        let shared = Arc::new(Mutex::new(Server {
            closed: false,
            next: 0,
            seats: Vec::new(),
            epoch: 1,
            save: save.into(),
        }));
        let service = shared.clone();
        let pending = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        thread::Builder::new().name("native-lobby".into()).spawn(move || {
            while !service.lock().unwrap().closed {
                match socket.accept() {
                    Ok((mut stream, peer)) => {
                        let IpAddr::V4(ip) = peer.ip() else { continue };
                        if !private_address(ip) || pending.load(Ordering::Relaxed) >= 4 {
                            continue;
                        }
                        let shared = service.clone();
                        let key = invite.key.clone();
                        let count = pending.clone();
                        count.fetch_add(1, Ordering::Relaxed);
                        let spawned = thread::Builder::new().name("native-player".into()).spawn(move || {
                            let _ = serve(&shared, &mut stream, &key);
                            count.fetch_sub(1, Ordering::Relaxed);
                        });
                        if spawned.is_err() {
                            pending.fetch_sub(1, Ordering::Relaxed);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(35)),
                    Err(_) => break,
                }
            }
        })?;
        Ok(Self { shared })
    }

    pub fn connected(&self) -> bool {
        !self.shared.lock().unwrap().seats.is_empty()
    }

    pub fn full(&self) -> bool {
        self.shared.lock().unwrap().seats.len() >= crate::MAX_GUESTS
    }

    /// The display number can be reused. Only the monotonic session ID owns inputs.
    pub fn player_number(&self, id: u64) -> Option<u8> {
        self.shared
            .lock()
            .unwrap()
            .seats
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.player)
    }

    /// Drain all ready players once, in connection order. A guest downloading the
    /// checkpoint never blocks the others or takes over their command queue.
    pub fn inputs(&self) -> Vec<(u64, Input)> {
        let now = Instant::now();
        self.shared
            .lock()
            .unwrap()
            .seats
            .iter_mut()
            .filter(|s| s.ready)
            .map(|s| (s.id, s.controls.poll(now)))
            .collect()
    }

    pub fn publish_to(&self, id: u64, snapshot: Snapshot) -> io::Result<()> {
        if !snapshot.valid() {
            return Err(bad("Cannot publish invalid game state"));
        }
        let mode = ControlMode::from_snapshot(&snapshot);
        let mut server = self.shared.lock().unwrap();
        // Disconnection between input dispatch and capture is harmless.
        let Some(seat) = server.seats.iter_mut().find(|seat| seat.id == id) else {
            return Ok(());
        };
        seat.mode.transition(mode, &mut seat.controls);
        seat.mode = mode;
        seat.state = Arc::new(snapshot);
        seat.published_events = seat.events.as_ref().map_or(0, Vec::len);
        if let Some(writer) = &seat.writer {
            writer.unpark();
        }
        Ok(())
    }

    /// Stage orders for each ready guest. Only publishing that guest's next world
    /// makes them eligible for delivery, even if a writer wakes up in between.
    pub fn broadcast(&self, events: &[PresentationEvent]) {
        if events.is_empty() {
            return;
        }
        let mut server = self.shared.lock().unwrap();
        for seat in server.seats.iter_mut().filter(|seat| seat.ready) {
            let Some(queue) = &mut seat.events else { continue };
            for event in events.iter().filter(|event| event.valid()) {
                if queue.len() == EVENT_BACKLOG {
                    // Dropping an arbitrary start or stop could leave a permanent
                    // effect. End this stalled connection instead of losing order.
                    seat.events = None;
                    if let Some(writer) = &seat.writer {
                        writer.unpark();
                    }
                    break;
                }
                queue.push(event.clone());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn input(&self) -> Option<(u64, Input)> {
        self.inputs().into_iter().next()
    }

    #[cfg(test)]
    pub(crate) fn publish(&self, snapshot: &Snapshot) -> io::Result<()> {
        let id = self.shared.lock().unwrap().seats[0].id;
        self.publish_to(id, snapshot.clone())
    }

    /// Update the initial checkpoint for the next arrival without invalidating
    /// live players' controls or making them reload the area.
    pub fn refresh_join_save(&self, save: Vec<u8>) -> io::Result<()> {
        if !save_valid(&save) {
            return Err(bad("Invalid checkpoint"));
        }
        let save = save.into();
        self.shared.lock().unwrap().save = save;
        Ok(())
    }

    /// The new scene is a barrier. Until the guest has restored it, no old input can
    /// be applied to a newly assigned companion, even if object IDs are reused.
    pub fn checkpoint(&self, save: Vec<u8>) -> io::Result<()> {
        if !save_valid(&save) {
            return Err(bad("Invalid checkpoint"));
        }
        let mut server = self.shared.lock().unwrap();
        server.epoch = server
            .epoch
            .checked_add(1)
            .ok_or_else(|| bad("Too many area changes"))?;
        server.save = save.into();
        for s in &mut server.seats {
            s.state = Arc::default();
            s.mode = ControlMode::Blocked;
            s.sent = 0;
            s.acknowledged = 0;
            s.controls = Controls::default();
            if let Some(events) = &mut s.events {
                events.clear();
            }
            s.published_events = 0;
            s.ready = false;
            if let Some(writer) = &s.writer {
                writer.unpark();
            }
        }
        Ok(())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let mut server = self.shared.lock().unwrap();
        server.closed = true;
        for s in server.seats.drain(..) {
            let _ = s.stream.shutdown(Shutdown::Both);
        }
    }
}

fn serve(shared: &Shared, s: &mut TcpStream, key: &str) -> io::Result<()> {
    // On Windows an accepted socket inherits nonblocking mode from the listener.
    s.set_nonblocking(false)?;
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(Duration::from_secs(4)))?;
    s.set_write_timeout(Some(TIMEOUT))?;
    let mut hello = [0; 72];
    s.read_exact(&mut hello)?;
    if &hello[..8] != MAGIC || !bool::from(hello[8..].ct_eq(key.as_bytes())) {
        return Err(bad("Bad invite"));
    }
    let (id, player) = {
        let mut server = shared.lock().unwrap();
        if server.closed || server.seats.len() >= crate::MAX_GUESTS {
            drop(server);
            s.write_all(b"BUSY")?;
            return Ok(());
        }
        server.next += 1;
        let id = server.next;
        let player = (2..=4)
            .find(|n| server.seats.iter().all(|s| s.player != *n))
            .ok_or_else(|| bad("No free player number"))?;
        server.seats.push(Seat {
            id,
            player,
            state: Arc::default(),
            mode: ControlMode::Blocked,
            sent: 0,
            acknowledged: 0,
            ready: false,
            controls: Controls::default(),
            events: Some(Vec::new()),
            published_events: 0,
            writer: None,
            stream: s.try_clone()?,
        });
        (id, player)
    };
    let result = run_session(shared, s, id, player);
    let _ = s.shutdown(Shutdown::Both);
    let mut server = shared.lock().unwrap();
    server.seats.retain(|seat| seat.id != id);
    result
}

fn run_session(shared: &Shared, s: &mut TcpStream, id: u64, player: u8) -> io::Result<()> {
    s.write_all(b"JOIN")?;
    s.write_all(&[player])?;
    let mut writer = s.try_clone()?;
    let service = shared.clone();
    thread::Builder::new()
        .name("native-replication".into())
        .spawn(move || {
            let _ = write_world(&service, &mut writer, id);
            let _ = writer.shutdown(Shutdown::Both);
        })?;
    let mut seq = 0;
    let mut start = Instant::now();
    let mut packets = 0;
    let mut epoch = 0;
    let mut began = Instant::now();
    s.set_read_timeout(Some(LOAD_TIMEOUT))?;
    loop {
        let cmd: Command = serde_json::from_slice(&read_vec(s, INPUT_LIMIT)?)?;
        let now = Instant::now();
        if now.duration_since(start) >= Duration::from_secs(1) {
            start = now;
            packets = 0;
        }
        packets += 1;
        if packets > 120 || cmd.seq <= seq || !cmd.input.valid() {
            return Err(bad("Invalid or stale controls"));
        }
        if seq == 0 {
            s.set_read_timeout(Some(TIMEOUT))?;
        }
        seq = cmd.seq;
        let mut server = shared.lock().unwrap();
        if epoch != server.epoch {
            epoch = server.epoch;
            began = now;
        }
        let Some(p) = server.seats.iter_mut().find(|p| p.id == id) else {
            return Ok(());
        };
        if cmd.epoch == epoch {
            if !(p.acknowledged..=p.sent).contains(&cmd.received) {
                return Err(bad("Invalid world acknowledgement"));
            }
            if p.sent - p.acknowledged >= MAX_IN_FLIGHT
                && cmd.received > p.acknowledged
                && let Some(writer) = &p.writer
            {
                writer.unpark();
            }
            p.acknowledged = cmd.received;
        }
        if cmd.epoch != epoch || !cmd.ready {
            if began.elapsed() > LOAD_TIMEOUT {
                return Err(bad("Guest took too long to load"));
            }
            // A slow frame must stop held movement without transferring ownership
            // of a character or an NPC conversation. Only a new checkpoint resets
            // readiness for an established connection.
            p.controls = Controls::default();
            continue;
        }
        began = now;
        p.ready = true;
        if p.mode.accepts(cmd.input) {
            p.controls.accept(cmd.input, now);
        }
    }
}

// The stream is reliable and ordered. Deltas refer to the previous frame actually
// written to this peer, never to an unsent render frame or another player's state.
fn encode_snapshot(previous: Option<&Snapshot>, state: &Snapshot, base: u32) -> io::Result<(u8, Vec<u8>)> {
    if !base.is_multiple_of(FULL_INTERVAL)
        && let Some(previous) = previous
        && let Some(data) = crate::delta::encode(previous, state, base)
        && data.len() <= SNAP_LIMIT
    {
        return Ok((DELTA, data));
    }
    let data = serde_json::to_vec(state)?;
    if data.len() > SNAP_LIMIT {
        return Err(bad("Too many visible characters"));
    }
    if data.len() >= 1024 {
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&data, 1);
        if packed.len() < data.len() {
            return Ok((COMPRESSED_WORLD, packed));
        }
    }
    Ok((WORLD, data))
}

fn decode_snapshot(kind: u8, data: &[u8]) -> io::Result<Snapshot> {
    let unpacked;
    let json = if kind == COMPRESSED_WORLD {
        unpacked = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, SNAP_LIMIT)
            .map_err(|_| bad("Invalid or oversized compressed snapshot"))?;
        unpacked.as_slice()
    } else {
        data
    };
    Ok(serde_json::from_slice(json)?)
}

fn write_world(shared: &Shared, s: &mut TcpStream, id: u64) -> io::Result<()> {
    let mut epoch = 0;
    let mut previous: Option<Arc<Snapshot>> = None;
    loop {
        let (version, save, state, base, events) = {
            let mut server = shared.lock().unwrap();
            let version = server.epoch;
            let save = server.save.clone();
            let Some(seat) = server.seats.iter_mut().find(|p| p.id == id) else {
                return Ok(());
            };
            seat.writer.get_or_insert_with(thread::current);
            let pending = seat
                .events
                .as_mut()
                .ok_or_else(|| bad("Presentation backlog exceeded"))?;
            // Bound queued old positions on a slow route. The next send always
            // reads the newest state. No socket work occurs under the mutex.
            if seat.sent - seat.acknowledged >= MAX_IN_FLIGHT {
                drop(server);
                thread::park_timeout(HEARTBEAT);
                continue;
            }
            let base = seat.sent;
            seat.sent = base.checked_add(1).ok_or_else(|| bad("Session is too long"))?;
            let count = std::mem::take(&mut seat.published_events);
            let events = if count == pending.len() {
                std::mem::take(pending)
            } else {
                pending.drain(..count).collect()
            };
            (version, save, seat.state.clone(), base, events)
        };
        if version != epoch {
            s.set_write_timeout(Some(LOAD_TIMEOUT))?;
            packet(s, CHECKPOINT, version, &save)?;
            s.set_write_timeout(Some(TIMEOUT))?;
            epoch = version;
            previous = None;
        }
        let (kind, data) = encode_snapshot(previous.as_deref(), &state, base)?;
        // The world record commits the preceding batches. A render poll between
        // packets must never recover a play before it sees the native order.
        for batch in events.chunks(EVENT_BATCH) {
            packet(s, EVENTS, epoch, &serde_json::to_vec(batch)?)?;
        }
        packet(s, kind, epoch, &data)?;
        previous = Some(state);
        thread::park_timeout(HEARTBEAT);
    }
}

#[derive(Default)]
struct Remote {
    epoch: u32,
    frames: u32,
    checkpoint: Option<Vec<u8>>,
    world: Option<Arc<Snapshot>>,
    events: Vec<PresentationEvent>,
    /// Validated events waiting for their world record. Invisible to poll_frame.
    staged: Vec<PresentationEvent>,
    received: Option<Instant>,
    input_epoch: u32,
    frame: Option<Instant>,
    commands: Controls,
}

pub enum GuestUpdate {
    Loading,
    Checkpoint(u32, Vec<u8>),
    World(Arc<Snapshot>),
    Offline,
}

pub struct Client {
    player: u8,
    remote: Arc<Mutex<Remote>>,
    live: Arc<AtomicBool>,
    stream: TcpStream,
}

impl Client {
    pub fn player_number(&self) -> u8 {
        self.player
    }

    pub fn connect(invite: &Invite, local: Ipv4Addr) -> io::Result<(Self, u32, Vec<u8>)> {
        Self::open(invite, local, PORT)
    }

    /// The networking helper passed a one-use credential over the child pipe.
    /// Never follow a remote address or a privileged port from this channel.
    pub fn join_lobby(channel: &str) -> io::Result<(Self, u32, Vec<u8>)> {
        let (port, code) = channel.split_once(' ').ok_or_else(|| bad("Missing local bridge"))?;
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|&p| p >= 1024)
            .ok_or_else(|| bad("Invalid bridge port"))?;
        let invite = Invite::parse(code)?;
        if invite.ip != Ipv4Addr::LOCALHOST {
            return Err(bad("Expected a local bridge"));
        }
        Self::open(&invite, Ipv4Addr::LOCALHOST, port)
    }

    pub(crate) fn open(invite: &Invite, local: Ipv4Addr, port: u16) -> io::Result<(Self, u32, Vec<u8>)> {
        let mut s = TcpStream::connect_timeout(&SocketAddr::from((invite.ip, port)), TIMEOUT)?;
        if s.local_addr()?.ip() != IpAddr::V4(local) {
            return Err(bad("Connection did not use the expected private interface"));
        }
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(TIMEOUT))?;
        s.set_write_timeout(Some(TIMEOUT))?;
        s.write_all(MAGIC)?;
        s.write_all(invite.key.as_bytes())?;
        let mut answer = [0; 4];
        s.read_exact(&mut answer)
            .map_err(|_| bad("Host rejected the invite or closed the session"))?;
        if &answer != b"JOIN" {
            return Err(bad("The session is full"));
        }
        let player = read_kind(&mut s)?;
        if !(2..=4).contains(&player) {
            return Err(bad("Unknown player slot"));
        }
        s.set_read_timeout(Some(LOAD_TIMEOUT))?;
        if read_kind(&mut s)? != CHECKPOINT {
            return Err(bad("Missing initial save"));
        }
        let epoch = read_number(&mut s)?;
        let save = read_vec(&mut s, SAVE_LIMIT)?;
        if !save_valid(&save) {
            return Err(bad("Expected a Dragon Age PC save"));
        }
        s.set_read_timeout(Some(TIMEOUT))?;
        let remote = Arc::new(Mutex::new(Remote {
            epoch,
            ..Default::default()
        }));
        let live = Arc::new(AtomicBool::new(true));
        let client = Self {
            player,
            remote,
            live,
            stream: s,
        };
        let incoming = client.remote.clone();
        let active = client.live.clone();
        let mut reader = client.stream.try_clone()?;
        thread::Builder::new().name("native-receive".into()).spawn(move || {
            let _ = read_world(&incoming, &mut reader);
            active.store(false, Ordering::Release);
            let _ = reader.shutdown(Shutdown::Both);
        })?;
        let outgoing = client.remote.clone();
        let active = client.live.clone();
        let mut writer = client.stream.try_clone()?;
        thread::Builder::new().name("native-send".into()).spawn(move || {
            let _ = send_controls(&outgoing, &active, &mut writer);
            active.store(false, Ordering::Release);
            let _ = writer.shutdown(Shutdown::Both);
        })?;
        Ok((client, epoch, save))
    }

    /// World-only consumers discard the associated presentation orders.
    pub fn poll(&self) -> GuestUpdate {
        self.poll_frame().0
    }

    /// Take one consistent view. Orders from the next world or checkpoint must
    /// never be resolved through the object map of an earlier poll.
    pub fn poll_frame(&self) -> (GuestUpdate, Vec<PresentationEvent>) {
        if !self.live.load(Ordering::Acquire) {
            return (GuestUpdate::Offline, Vec::new());
        }
        let mut remote = self.remote.lock().unwrap();
        if let Some(save) = remote.checkpoint.take() {
            return (GuestUpdate::Checkpoint(remote.epoch, save), Vec::new());
        }
        if remote.received.is_none_or(|at| at.elapsed() > Duration::from_secs(1)) {
            // A stalled connection can resume without changing epoch. Expire
            // brief hits while retaining the lifetime of attached effects.
            remote.events.retain(|event| !event.transient());
            return (GuestUpdate::Loading, Vec::new());
        }
        let Some(world) = remote.world.clone() else {
            return (GuestUpdate::Loading, Vec::new());
        };
        if remote.input_epoch != remote.epoch {
            remote.events.clear();
        }
        (GuestUpdate::World(world), std::mem::take(&mut remote.events))
    }

    pub fn submit(&self, epoch: u32, input: Option<Input>) {
        let mut remote = self.remote.lock().unwrap();
        remote.input_epoch = epoch;
        remote.frame = input.map(|_| Instant::now());
        if let Some(i) = input.filter(|_| remote.epoch == epoch) {
            remote.commands.accept(i, Instant::now());
        } else {
            remote.commands = Controls::default();
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

fn read_kind(s: &mut TcpStream) -> io::Result<u8> {
    let mut kind = [0];
    s.read_exact(&mut kind)?;
    Ok(kind[0])
}

fn receive_events(remote: &Mutex<Remote>, epoch: u32, data: &[u8]) -> io::Result<()> {
    let batch: Vec<PresentationEvent> = serde_json::from_slice(data)?;
    if batch.is_empty() || batch.len() > EVENT_BATCH || !batch.iter().all(PresentationEvent::valid) {
        return Err(bad("Invalid presentation batch"));
    }
    let mut state = remote.lock().unwrap();
    if epoch == 0 || epoch != state.epoch {
        return Err(bad("Unexpected presentation epoch"));
    }
    if state.events.len() + state.staged.len() + batch.len() > EVENT_BACKLOG {
        return Err(bad("Presentation backlog exceeded"));
    }
    state.staged.extend(batch);
    Ok(())
}

fn read_world(remote: &Mutex<Remote>, s: &mut TcpStream) -> io::Result<()> {
    loop {
        let kind = read_kind(s)?;
        let epoch = read_number(s)?;
        match kind {
            CHECKPOINT => {
                s.set_read_timeout(Some(LOAD_TIMEOUT))?;
                let save = read_vec(s, SAVE_LIMIT)?;
                s.set_read_timeout(Some(TIMEOUT))?;
                let mut state = remote.lock().unwrap();
                if epoch <= state.epoch || !save_valid(&save) {
                    return Err(bad("Unexpected save"));
                }
                *state = Remote {
                    epoch,
                    checkpoint: Some(save),
                    ..Default::default()
                };
            }
            EVENTS => receive_events(remote, epoch, &read_vec(s, EVENT_LIMIT)?)?,
            WORLD | COMPRESSED_WORLD | DELTA => {
                let bytes = read_vec(s, SNAP_LIMIT)?;
                let snapshot = if kind == DELTA {
                    let (prior, base) = {
                        let state = remote.lock().unwrap();
                        (
                            state.world.clone().ok_or_else(|| bad("Missing delta base"))?,
                            state.frames,
                        )
                    };
                    crate::delta::decode(&prior, &bytes, base)?
                } else {
                    decode_snapshot(kind, &bytes)?
                };
                if !snapshot.valid() {
                    return Err(bad("Invalid snapshot"));
                }
                let mut state = remote.lock().unwrap();
                if epoch != state.epoch {
                    return Err(bad("Wrong snapshot epoch"));
                }
                state.frames = state.frames.checked_add(1).ok_or_else(|| bad("Session is too long"))?;
                if let Some(previous) = state.world.as_deref() {
                    ControlMode::from_snapshot(previous)
                        .transition(ControlMode::from_snapshot(&snapshot), &mut state.commands);
                }
                state.world = Some(Arc::new(snapshot));
                let Remote { events, staged, .. } = &mut *state;
                events.append(staged);
                state.received = Some(Instant::now());
            }
            _ => return Err(bad("Unexpected message")),
        }
    }
}

fn send_controls(remote: &Mutex<Remote>, live: &AtomicBool, s: &mut TcpStream) -> io::Result<()> {
    let mut seq = 0;
    while live.load(Ordering::Acquire) {
        seq += 1;
        let cmd = {
            let mut state = remote.lock().unwrap();
            let ready = state.input_epoch == state.epoch
                && state.frame.is_some_and(|t| t.elapsed() < super::STALE)
                && state.received.is_some_and(|t| t.elapsed() < Duration::from_secs(1));
            Command {
                seq,
                ready,
                epoch: state.epoch,
                received: state.frames,
                input: if ready {
                    state.commands.poll(Instant::now())
                } else {
                    Input::default()
                },
            }
        };
        write_vec(s, &serde_json::to_vec(&cmd)?, INPUT_LIMIT)?;
        thread::sleep(TICK);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Unit;

    fn eventually(mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for peer");
            thread::sleep(Duration::from_millis(8));
        }
    }

    #[test]
    fn in_place_joins_reject_nonlocal_or_invalid_helper_addresses() {
        let key = "a".repeat(64);
        for channel in [
            format!("65536 DAO2:127.0.0.1:{key}"),
            format!("1023 DAO2:127.0.0.1:{key}"),
            format!("1234 DAO2:100.64.0.1:{key}"),
            "1234 invalid".into(),
        ] {
            assert!(Client::join_lobby(&channel).is_err());
        }
    }

    #[test]
    fn compressed_world_has_the_same_size_and_validation_limits() {
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0; SNAP_LIMIT + 1], 1);
        assert!(decode_snapshot(COMPRESSED_WORLD, &packed).is_err());
        assert!(decode_snapshot(COMPRESSED_WORLD, b"invalid").is_err());
    }

    #[test]
    fn reassignment_invalidates_the_old_actors_input_on_both_ends() {
        let now = Instant::now();
        let mut controls = Controls::default();
        let order = Input {
            caster: Some(11),
            walk: Some([1., 0., 0.]),
            y: 1.,
            ..Default::default()
        };
        controls.accept(
            Input {
                next: true,
                ..Default::default()
            },
            now,
        );
        controls.accept(order, now);
        assert!(ControlMode::Play(11).accepts(order));
        assert!(!ControlMode::Play(12).accepts(order));
        ControlMode::Play(11).transition(ControlMode::Play(12), &mut controls);
        assert!(controls.poll(now).next);
        let next = controls.poll(now);
        assert!(next.walk.is_none() && next.y == 0.);
    }

    #[test]
    fn dialogue_input_is_exclusive_bounded_and_delivered_once() {
        let mut snapshot = Snapshot {
            dialogue: Some(crate::DialogueView {
                generation: 3,
                guest_turn: true,
                speaker: 2,
                viewer: 2,
                votes: [None; 4],
                line: "Hello.".into(),
                replies: vec!["Goodbye.".into()],
            }),
            ..Snapshot::default()
        };
        assert!(snapshot.valid());
        let mode = ControlMode::from_snapshot(&snapshot);
        let reply = Input {
            reply: Some((3, 1)),
            ..Input::default()
        };
        assert!(reply.valid() && mode.accepts(reply));
        assert!(!mode.accepts(Input::default()));
        assert!(!ControlMode::Play(7).accepts(reply));
        assert!(!mode.accepts(Input {
            reply: Some((2, 1)),
            ..reply
        }));
        assert!(!mode.accepts(Input {
            reply: Some((3, 2)),
            ..reply
        }));
        assert!(
            !Input {
                reply: Some((0, 0)),
                ..reply
            }
            .valid()
        );
        assert!(
            !Input {
                reply: Some((3, crate::DialogueView::MAX_REPLIES + 1)),
                ..reply
            }
            .valid()
        );
        assert!(!Input { attack: true, ..reply }.valid());
        let mut controls = Controls::default();
        let now = Instant::now();
        controls.accept(reply, now);
        controls.accept(Input::default(), now);
        assert_eq!(controls.poll(now).reply, reply.reply);
        assert!(controls.poll(now).reply.is_none());
        controls.accept(reply, now);
        assert_eq!(controls.poll(now).reply, reply.reply);
        assert!(controls.poll(now).reply.is_none());
        snapshot.dialogue.as_mut().unwrap().guest_turn = false;
        assert!(!snapshot.valid(), "a speaker cannot receive a listener's view");
        snapshot.dialogue.as_mut().unwrap().speaker = 1;
        let listener = ControlMode::from_snapshot(&snapshot);
        assert!(listener.accepts(reply));
        assert!(!listener.accepts(Input {
            reply: Some((3, 0)),
            ..reply
        }));
        snapshot.dialogue.as_mut().unwrap().votes[1] = Some(1);
        assert!(snapshot.valid());
        snapshot.dialogue.as_mut().unwrap().replies[0] = "   ".into();
        assert!(!snapshot.valid());
        assert!(!ControlMode::from_snapshot(&snapshot).accepts(reply));
        snapshot.dialogue.as_mut().unwrap().votes[1] = Some(0);
        assert!(!snapshot.valid());
        snapshot.dialogue.as_mut().unwrap().votes[1] = None;
        let line = r#"""#.repeat(crate::DialogueView::MAX_TEXT);
        let view = snapshot.dialogue.as_mut().unwrap();
        view.line = line.clone();
        view.replies = vec![line; usize::from(crate::DialogueView::MAX_REPLIES)];
        assert!(snapshot.valid());
        assert!(serde_json::to_vec(&snapshot).unwrap().len() <= SNAP_LIMIT);
        snapshot.dialogue.as_mut().unwrap().replies.push("extra".into());
        assert!(!snapshot.valid());
    }

    #[test]
    fn bounded_framing_rejects_bad_saves_and_oversized_input() {
        assert!(!save_valid(&[0; 32]));
        assert!(read_vec(&mut (1000000u32.to_be_bytes().as_slice()), INPUT_LIMIT).is_err());
        assert!(read_vec(&mut (&[0u8; 4][..]), SNAP_LIMIT).is_err());
    }

    #[test]
    fn targeting_and_character_actions_fit_the_input_frame() {
        let mut cmd = Command {
            epoch: u32::MAX,
            received: u32::MAX,
            seq: u32::MAX,
            ready: true,
            input: Input {
                seq: u32::MAX,
                x: -f32::MIN_POSITIVE,
                y: -f32::MIN_POSITIVE,
                yaw: -f32::MIN_POSITIVE,
                zoom: 12.345678,
                pause: Some(false),
                caster: Some(u32::MAX - 1),
                pick: Some((u32::MAX, crate::AimPick::Point([-f32::MIN_POSITIVE; 3]))),
                ..Input::default()
            },
        };
        assert!(cmd.input.valid());
        assert!(serde_json::to_vec(&cmd).unwrap().len() <= INPUT_LIMIT);
        cmd.input.pick = None;
        cmd.input.gear = Some(crate::GearAction::LevelUp {
            attributes: [100; 6],
            abilities: [crate::MAX_TALENT_ID; 16],
            specialization: crate::MAX_TALENT_ID,
        });
        assert!(cmd.input.valid());
        assert!(serde_json::to_vec(&cmd).unwrap().len() <= INPUT_LIMIT);
    }

    #[test]
    fn crowded_area_with_escaped_labels_fits_the_snapshot_frame() {
        let label = "\\".repeat(192);
        let mut state = Snapshot {
            area_tag: label.clone(),
            message: "\\".repeat(512),
            actor: Some(1),
            selection: vec![1, 2, 3, 4],
            modes: (1..=Snapshot::MAX_MODES as i32).collect(),
            cooldowns: (1..=Snapshot::MAX_COOLDOWNS as i32)
                .map(|id| (id, label.clone(), 1., 2.))
                .collect(),
            ..Snapshot::default()
        };
        for id in 1..=Snapshot::MAX_UNITS as u32 {
            state.units.push(Unit {
                id,
                tag: label.clone(),
                template: label.clone(),
                hp: 10.,
                party: id <= 4,
                position: [-f32::MIN_POSITIVE; 3],
                ..Unit::default()
            });
        }
        for id in 1..=Snapshot::MAX_PROPS as u32 {
            state.props.push(crate::Prop {
                id: id + Snapshot::MAX_UNITS as u32,
                tag: label.clone(),
                template: label.clone(),
                position: [-f32::MIN_POSITIVE; 3],
                door: true,
                state: 65535,
            });
        }
        assert!(state.valid());
        let data = serde_json::to_vec(&state).unwrap();
        assert!(data.len() <= SNAP_LIMIT);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&data, 1);
        assert!(packed.len() < data.len() / 4);
        assert_eq!(decode_snapshot(COMPRESSED_WORLD, &packed).unwrap(), state);
    }

    fn loopback() -> (Host, Invite, u16, Vec<u8>) {
        let ip = Ipv4Addr::LOCALHOST;
        let invite = Invite::new(ip).unwrap();
        let listener = TcpListener::bind((ip, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut save = b"GFF V4.0PC  SAVEV1.1".to_vec();
        save.resize(8192, 0);
        let host = Host::listen(listener, invite.clone(), save.clone()).unwrap();
        (host, invite, port, save)
    }

    fn placement(object: u32) -> PresentationEvent {
        PresentationEvent::Place { object, row: 123 }
    }

    #[test]
    fn presentation_batches_validate_size_epoch_and_events_before_appending() {
        let remote = Mutex::new(Remote {
            epoch: 2,
            world: Some(Arc::default()),
            ..Remote::default()
        });
        let encode = |events: &[PresentationEvent]| serde_json::to_vec(events).unwrap();
        let data = encode(&[placement(42)]);
        assert!(receive_events(&remote, 1, &data).is_err());
        assert!(receive_events(&remote, 2, b"[]").is_err());
        assert!(receive_events(&remote, 2, &encode(&[placement(42), placement(0)])).is_err());
        assert!(receive_events(&remote, 2, &encode(&vec![placement(42); EVENT_BATCH + 1])).is_err());
        assert!(remote.lock().unwrap().events.is_empty());
        let batch = encode(&vec![placement(42); EVENT_BATCH]);
        for _ in 0..EVENT_BACKLOG / EVENT_BATCH {
            receive_events(&remote, 2, &batch).unwrap();
        }
        assert!(receive_events(&remote, 2, &data).is_err());
        assert_eq!(remote.lock().unwrap().staged.len(), EVENT_BACKLOG);
        assert!(remote.lock().unwrap().events.is_empty());
        assert_eq!(remote.lock().unwrap().frames, 0);
    }

    #[test]
    fn a_split_publication_releases_its_events_and_world_together() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut writer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut reader, _) = listener.accept().unwrap();
        let remote = Arc::new(Mutex::new(Remote {
            epoch: 1,
            world: Some(Arc::default()),
            ..Default::default()
        }));
        let incoming = remote.clone();
        let receiver = thread::spawn(move || read_world(&incoming, &mut reader));
        packet(&mut writer, EVENTS, 1, &serde_json::to_vec(&[placement(42)]).unwrap()).unwrap();
        eventually(|| !remote.lock().unwrap().staged.is_empty());
        {
            let state = remote.lock().unwrap();
            assert!(state.events.is_empty());
            assert_eq!(state.world.as_ref().unwrap().world_ms, 0);
            assert_eq!(state.frames, 0);
        }
        let next = Snapshot {
            world_ms: 100,
            ..Default::default()
        };
        let (kind, data) = encode_snapshot(None, &next, 0).unwrap();
        packet(&mut writer, kind, 1, &data).unwrap();
        eventually(|| remote.lock().unwrap().frames == 1);
        {
            let state = remote.lock().unwrap();
            assert_eq!(state.events, [placement(42)]);
            assert!(state.staged.is_empty());
            assert_eq!(state.world.as_ref().unwrap().world_ms, 100);
        }
        drop(writer);
        assert!(receiver.join().unwrap().is_err());
    }

    #[test]
    fn a_heartbeat_cannot_send_events_before_their_per_guest_publication() {
        let (host, invite, port, _) = loopback();
        let (guest, epoch, _) = Client::open(&invite, invite.ip, port).unwrap();
        guest.submit(epoch, Some(Input::default()));
        eventually(|| host.inputs().len() == 1);
        host.broadcast(&[placement(42)]);
        // After two more heartbeats the stream must have processed any batches
        // sent after the first. Neither heartbeat includes the new object.
        let frames = guest.remote.lock().unwrap().frames;
        eventually(|| guest.remote.lock().unwrap().frames >= frames + 2);
        let (world, cues) = guest.poll_frame();
        assert!(matches!(world, GuestUpdate::World(s) if s.world_ms == 0));
        assert!(cues.is_empty());
        host.publish_to(
            1,
            Snapshot {
                world_ms: 123,
                units: vec![Unit {
                    id: 42,
                    hp: 10.,
                    ..Unit::default()
                }],
                ..Snapshot::default()
            },
        )
        .unwrap();
        eventually(|| !guest.remote.lock().unwrap().events.is_empty());
        let (world, cues) = guest.poll_frame();
        assert!(matches!(world, GuestUpdate::World(s) if s.world_ms == 123 && s.units[0].id == 42));
        assert_eq!(cues, [placement(42)]);
        assert!(guest.poll_frame().1.is_empty());
    }

    #[test]
    fn ordered_events_are_delivered_once_only_to_ready_peers_and_reset_on_checkpoint() {
        let (host, invite, port, save) = loopback();
        let (guest, epoch, _) = Client::open(&invite, invite.ip, port).unwrap();
        let (loading, _, _) = Client::open(&invite, invite.ip, port).unwrap();
        guest.submit(epoch, Some(Input::default()));
        eventually(|| host.inputs().len() == 1);
        let expected: Vec<_> = (1..=EVENT_BATCH as u32 + 3).map(placement).collect();
        host.broadcast(&expected[..2]);
        host.broadcast(&expected[2..]);
        host.publish(&Snapshot::default()).unwrap();
        eventually(|| guest.remote.lock().unwrap().events.len() == expected.len());
        assert_eq!(guest.poll_frame().1, expected);
        assert!(guest.poll_frame().1.is_empty());
        loading.submit(epoch, Some(Input::default()));
        eventually(|| host.inputs().len() == 2);
        host.broadcast(&[placement(77)]);
        host.publish_to(2, Snapshot::default()).unwrap();
        eventually(|| !loading.remote.lock().unwrap().events.is_empty());
        assert_eq!(loading.poll_frame().1, [placement(77)]);
        assert!(guest.poll_frame().1.is_empty());
        host.publish_to(1, Snapshot::default()).unwrap();
        eventually(|| !guest.remote.lock().unwrap().events.is_empty());
        host.broadcast(&[placement(78)]);
        host.checkpoint(save).unwrap();
        eventually(|| matches!(guest.poll(), GuestUpdate::Checkpoint(2, _)));
        guest.submit(2, Some(Input::default()));
        eventually(|| matches!(host.inputs().as_slice(), [(1, _)]));
        host.broadcast(&[placement(79)]);
        host.publish_to(1, Snapshot::default()).unwrap();
        eventually(|| !guest.remote.lock().unwrap().events.is_empty());
        assert_eq!(guest.poll_frame().1, [placement(79)]);
    }

    #[test]
    fn full_presentation_queue_disconnects_only_the_stalled_peer() {
        let (host, invite, port, _) = loopback();
        let (slow, epoch, _) = Client::open(&invite, invite.ip, port).unwrap();
        let (healthy, _, _) = Client::open(&invite, invite.ip, port).unwrap();
        slow.submit(epoch, Some(Input::default()));
        eventually(|| host.inputs().len() == 1);
        // Fill the entire queue atomically, before the second guest finishes loading.
        host.broadcast(&vec![placement(42); EVENT_BACKLOG + 1]);
        eventually(|| matches!(slow.poll(), GuestUpdate::Offline));
        healthy.submit(epoch, Some(Input::default()));
        eventually(|| matches!(host.inputs().as_slice(), [(2, _)]));
        host.broadcast(&[placement(99)]);
        host.publish_to(2, Snapshot::default()).unwrap();
        eventually(|| !healthy.remote.lock().unwrap().events.is_empty());
        assert_eq!(healthy.poll_frame().1, [placement(99)]);
        assert_eq!(host.player_number(2), Some(3));
    }

    #[test]
    fn three_guests_receive_their_own_actor_and_send_independent_orders() {
        let (host, invite, port, mut save) = loopback();
        let party: Vec<_> = (11..=13)
            .map(|id| Unit {
                id,
                party: true,
                hp: 10.,
                ..Unit::default()
            })
            .collect();
        let guests = [2u8, 3, 4].map(|player| {
            if player == 4 {
                // Only the late joiner should load this newer save, still in epoch 1.
                save[42] = 17;
                host.refresh_join_save(save.clone()).unwrap();
            }
            let (guest, epoch, data) = Client::open(&invite, invite.ip, port).unwrap();
            assert_eq!(epoch, 1);
            assert_eq!(data, save);
            assert_eq!(guest.player_number(), player);
            let id = u64::from(player - 1);
            assert_eq!(host.player_number(id), Some(player));
            let actor = Some(9 + u32::from(player));
            host.publish_to(
                id,
                Snapshot {
                    actor,
                    units: party.clone(),
                    ..Snapshot::default()
                },
            )
            .unwrap();
            eventually(|| matches!(guest.poll(), GuestUpdate::World(s) if s.actor == actor));
            guest
        });
        assert!(host.full());
        assert!(Client::open(&invite, invite.ip, port).is_err());
        for guest in &guests {
            let player = guest.player_number();
            assert!(matches!(guest.poll(), GuestUpdate::World(s) if s.actor == Some(9 + u32::from(player))));
            guest.submit(
                1,
                Some(Input {
                    caster: Some(9 + u32::from(player)),
                    walk: Some([f32::from(player), 0., 0.]),
                    ..Input::default()
                }),
            );
        }
        let mut orders = std::collections::HashSet::new();
        eventually(|| {
            for (id, input) in host.inputs() {
                if let Some(point) = input.walk {
                    assert!(orders.insert(id), "duplicate order for guest {id}");
                    assert_eq!(input.caster, Some(10 + id as u32));
                    assert_eq!(point, [id as f32 + 1., 0., 0.]);
                }
            }
            orders.len() == guests.len()
        });

        save[55] = 23;
        host.checkpoint(save.clone()).unwrap();
        assert!(host.inputs().is_empty());
        for guest in &guests {
            eventually(|| matches!(guest.poll(), GuestUpdate::Checkpoint(2, data) if data == save));
        }
        // Player 3 finishes loading first. The other guests cannot reuse their old input.
        guests[1].submit(2, Some(Input::default()));
        eventually(|| matches!(host.inputs().as_slice(), [(2, input)] if input.walk.is_none()));
    }

    #[test]
    fn stalled_guest_resumes_at_latest_frame_and_reconnects_with_a_fresh_seat() {
        let (host, invite, port, save) = loopback();
        // Use the real receiver but control acknowledgements manually on this socket.
        let mut slow = TcpStream::connect((invite.ip, port)).unwrap();
        slow.set_read_timeout(Some(TIMEOUT)).unwrap();
        slow.write_all(MAGIC).unwrap();
        slow.write_all(invite.key.as_bytes()).unwrap();
        let mut answer = [0; 5];
        slow.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"JOIN\x02");
        let remote = Arc::new(Mutex::new(Remote::default()));
        let incoming = remote.clone();
        let mut reader = slow.try_clone().unwrap();
        let receiver = thread::spawn(move || read_world(&incoming, &mut reader));
        let acknowledge = |s: &mut TcpStream, seq, received| {
            let cmd = Command {
                epoch: 1,
                seq,
                received,
                ready: true,
                input: Input::default(),
            };
            write_vec(s, &serde_json::to_vec(&cmd).unwrap(), INPUT_LIMIT).unwrap();
        };
        let frame = |world_ms| Snapshot {
            world_ms,
            ..Snapshot::default()
        };
        eventually(|| {
            host.publish_to(1, frame(1)).unwrap();
            remote.lock().unwrap().frames == MAX_IN_FLIGHT
        });
        let (healthy, _, _) = Client::open(&invite, invite.ip, port).unwrap();
        assert_eq!(healthy.player_number(), 3);
        // The slow peer is ready, but acknowledges no world frames yet.
        acknowledge(&mut slow, 1, 0);
        eventually(|| matches!(host.inputs().as_slice(), [(1, _)]));
        let mut events = Vec::new();
        for tick in 2..=i64::from(MAX_IN_FLIGHT) + 2 {
            let event = placement(tick as u32);
            host.broadcast(std::slice::from_ref(&event));
            events.push(event);
            host.publish_to(1, frame(tick)).unwrap();
            host.publish_to(2, frame(100 + tick)).unwrap();
            eventually(|| matches!(healthy.poll(), GuestUpdate::World(s) if s.world_ms == 100 + tick));
        }
        assert_eq!(remote.lock().unwrap().frames, MAX_IN_FLIGHT);
        assert!(remote.lock().unwrap().events.is_empty());
        // Free just one slot. The next delta must skip every superseded intermediate frame.
        acknowledge(&mut slow, 2, 1);
        eventually(|| remote.lock().unwrap().events == events);
        assert_eq!(remote.lock().unwrap().frames, MAX_IN_FLIGHT + 1);
        let latest = remote.lock().unwrap().world.clone().unwrap();
        assert_eq!(latest.world_ms, i64::from(MAX_IN_FLIGHT) + 2);

        // An acknowledgement ahead of the stream must close only this connection.
        acknowledge(&mut slow, 3, MAX_IN_FLIGHT + 2);
        eventually(|| host.player_number(1).is_none());
        assert!(receiver.join().unwrap().is_err());
        let (replacement, epoch, data) = Client::open(&invite, invite.ip, port).unwrap();
        assert_eq!(data, save);
        assert_eq!(replacement.player_number(), 2);
        assert_eq!(host.player_number(3), Some(2));
        let mut resumed = frame(200);
        resumed.actor = Some(7);
        resumed.units.push(Unit {
            id: 7,
            hp: 10.,
            party: true,
            ..Unit::default()
        });
        host.publish_to(3, resumed).unwrap();
        host.publish_to(1, frame(999)).unwrap();
        host.publish_to(2, frame(300)).unwrap();
        eventually(|| matches!(replacement.poll(), GuestUpdate::World(s) if s.world_ms == 200));
        eventually(|| matches!(healthy.poll(), GuestUpdate::World(s) if s.world_ms == 300));

        // A stalled render loop must release held movement without giving up the seat.
        replacement.submit(
            epoch,
            Some(Input {
                x: 1.,
                ..Input::default()
            }),
        );
        eventually(|| matches!(host.inputs().as_slice(), [(3, input)] if input.x == 1.));
        thread::sleep(crate::STALE + 2 * TICK);
        eventually(|| matches!(host.inputs().as_slice(), [(3, input)] if input.x == 0. && input.y == 0.));
        assert_eq!(host.player_number(3), Some(2));
    }

    #[test]
    fn two_native_endpoints_require_invite_and_epoch_and_reconnect() {
        let (host, invite, port, mut save) = loopback();
        let ip = invite.ip;
        assert!(Client::open(&Invite::new(ip).unwrap(), ip, port).is_err());
        let (guest, epoch, data) = Client::join_lobby(&format!("{port} {}", invite.code())).unwrap();
        assert_eq!(save, data);
        assert_eq!(host.player_number(1), Some(2));
        let snap = Snapshot {
            actor: Some(7),
            units: (7..=8)
                .map(|id| Unit {
                    id,
                    hp: 3.,
                    party: true,
                    ..Unit::default()
                })
                .collect(),
            ..Snapshot::default()
        };
        host.publish(&snap).unwrap();
        eventually(|| matches!(guest.poll(),GuestUpdate::World(s) if *s==snap));
        guest.submit(
            epoch,
            Some(Input {
                y: 1.,
                attack: true,
                attack_target: Some(13),
                caster: Some(7),
                ..Input::default()
            }),
        );
        eventually(|| {
            host.input()
                .is_some_and(|(_, i)| i.attack && i.y == 1. && i.caster == Some(7) && i.attack_target == Some(13))
        });
        assert!(!host.input().unwrap().1.attack);
        guest.submit(
            epoch,
            Some(Input {
                ability: true,
                talent: Some(300_100),
                caster: Some(7),
                ..Input::default()
            }),
        );
        eventually(|| {
            host.input()
                .is_some_and(|(_, i)| i.ability && i.talent == Some(300_100) && i.caster == Some(7))
        });
        assert!(host.input().unwrap().1.talent.is_none());
        let mut aiming = snap.clone();
        aiming.paused = true;
        aiming.tactical_pause = true;
        aiming.selection = vec![7, 8];
        aiming.aim = Some((11, 300_100));
        aiming.cooldowns.push((17, String::new(), 1., 4.));
        aiming.modes.push(23);
        host.publish(&aiming).unwrap();
        eventually(|| matches!(guest.poll(), GuestUpdate::World(s) if *s == aiming));
        guest.submit(
            epoch,
            Some(Input {
                selection: Some(0b0011),
                ..Input::default()
            }),
        );
        eventually(|| host.input().is_some_and(|(_, i)| i.selection == Some(0b0011)));
        assert!(host.input().unwrap().1.selection.is_none());
        let pick = Some((11, crate::AimPick::Point([24.5, 3.2, -1.])));
        guest.submit(
            epoch,
            Some(Input {
                caster: Some(7),
                pick,
                pause: Some(false),
                ..Input::default()
            }),
        );
        eventually(|| {
            host.input()
                .is_some_and(|(_, i)| i.caster == Some(7) && i.pick == pick && i.pause == Some(false))
        });
        let idle = host.input().unwrap().1;
        assert!(idle.pick.is_none() && idle.pause.is_none());
        aiming.tactical_pause = false;
        host.publish(&aiming).unwrap();
        eventually(|| matches!(guest.poll(), GuestUpdate::World(s) if *s == aiming));
        guest.submit(
            epoch,
            Some(Input {
                pause: Some(false),
                caster: Some(7),
                pick,
                ..Input::default()
            }),
        );
        thread::sleep(3 * TICK);
        let blocked = host.input().unwrap().1;
        assert!(blocked.pick.is_none() && blocked.pause.is_none());
        guest.submit(
            epoch,
            Some(Input {
                toggle_all: true,
                ..Input::default()
            }),
        );
        thread::sleep(3 * TICK);
        assert!(!host.input().unwrap().1.changes_party());
        save[55] = 23;
        host.checkpoint(save.clone()).unwrap();
        assert!(host.input().is_none());
        let mut next = 0;
        eventually(|| match guest.poll() {
            GuestUpdate::Checkpoint(id, b) => {
                next = id;
                assert_eq!(b, save);
                true
            }
            _ => false,
        });
        assert!(next > epoch);
        guest.submit(
            epoch,
            Some(Input {
                selection: Some(0b0110),
                ..Input::default()
            }),
        );
        thread::sleep(Duration::from_millis(85));
        assert!(host.input().is_none());
        guest.submit(next, Some(Input::default()));
        eventually(|| host.input().is_some_and(|(_, i)| !i.changes_party()));
        drop(guest);
        eventually(|| !host.connected());
        let (second, resumed, copy) = Client::open(&invite, ip, port).unwrap();
        assert_eq!(resumed, next);
        assert_eq!(copy, save);
        drop(host);
        eventually(|| matches!(second.poll(), GuestUpdate::Offline));
    }
}

#[cfg(test)]
mod wire_cost {
    use super::*;
    use crate::{Prop, Unit};

    /// Includes the actual nine-byte record header and periodic full snapshots.
    /// No game data, sockets, timers or external services are required.
    #[test]
    fn four_movers_in_a_crowded_area() -> io::Result<()> {
        let mut state = Snapshot {
            actor: Some(2),
            area: 500,
            area_tag: "village".into(),
            units: (1..=128)
                .map(|id| Unit {
                    id,
                    tag: format!("creature_{id}"),
                    template: format!("template_{}", id % 18),
                    hp: 100.,
                    stamina: 70.,
                    speed: 1.,
                    party: id <= 4,
                    moving: id <= 4,
                    position: [id as f32, 1., 0.],
                    ..Default::default()
                })
                .collect(),
            props: (129..=256)
                .map(|id| Prop {
                    id,
                    tag: format!("prop_{id}"),
                    template: "chest".into(),
                    position: [0., id as f32, 0.],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let mut received = None;
        let (mut full, mut raw, mut wire) = (0, 0, 0);
        for frame in 0..300 {
            state.world_ms = i64::from(frame) * 33;
            for unit in &mut state.units[..4] {
                unit.position[1] += 0.1;
                unit.facing += 0.25;
            }
            let (kind, data) = encode_snapshot(received.as_ref(), &state, frame)?;
            raw += 9 + serde_json::to_vec(&state)?.len();
            wire += 9 + data.len();
            let decoded = if kind == DELTA {
                assert_eq!(data.len(), 16 + 4 * 21);
                crate::delta::decode(received.as_ref().unwrap(), &data, frame)?
            } else {
                full += 1;
                decode_snapshot(kind, &data)?
            };
            assert_eq!(decoded, state);
            received = Some(decoded);
        }
        eprintln!("300 updates, {full} keyframes, {raw} bytes full JSON vs {wire} bytes on stream");
        assert_eq!(full, 5);
        assert!(wire < raw / 50);
        Ok(())
    }
}
