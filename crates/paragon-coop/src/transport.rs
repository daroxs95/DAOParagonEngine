//! Length-prefixed TCP on localhost or the verified private network. The game's render thread
//! never waits for a socket. Only the host can send saves, and no path is part of the protocol.
use super::{Controls, Input, Invite, PORT, Snapshot, private_address};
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

pub(crate) const MAGIC: &[u8; 8] = b"DAONAT06";
const SAVE_LIMIT: usize = 64 * 1024 * 1024;
// Includes two bounded lists of world objects and escaped labels in a crowded area.
const SNAP_LIMIT: usize = 384 * 1024;
// Includes a bounded level-up plan. No client strings or arbitrary commands.
const INPUT_LIMIT: usize = 768;
const TICK: Duration = Duration::from_millis(33);
const TIMEOUT: Duration = Duration::from_secs(8);
const LOAD_TIMEOUT: Duration = Duration::from_secs(120);
const CHECKPOINT: u8 = 1;
const WORLD: u8 = 2;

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
    write_vec(s, data, if kind == CHECKPOINT { SAVE_LIMIT } else { SNAP_LIMIT })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    epoch: u32,
    seq: u32,
    ready: bool,
    input: Input,
}

struct Seat {
    id: u64,
    ready: bool,
    controls: Controls,
    stream: TcpStream,
}

struct Server {
    closed: bool,
    next: u64,
    seat: Option<Seat>,
    epoch: u32,
    save: Arc<[u8]>,
    state: Arc<[u8]>,
    playing: bool,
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
            seat: None,
            epoch: 1,
            save: save.into(),
            state: serde_json::to_vec(&Snapshot::default())?.into(),
            playing: false,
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
        self.shared.lock().unwrap().seat.is_some()
    }

    pub fn input(&self) -> Option<(u64, Input)> {
        let mut server = self.shared.lock().unwrap();
        let s = server.seat.as_mut()?;
        s.ready.then(|| (s.id, s.controls.poll(Instant::now())))
    }

    pub fn publish(&self, snapshot: &Snapshot) -> io::Result<()> {
        if !snapshot.valid() {
            return Err(bad("Cannot publish invalid game state"));
        }
        let data = serde_json::to_vec(snapshot)?;
        if data.len() > SNAP_LIMIT {
            return Err(bad("Too many visible characters"));
        }
        let mut server = self.shared.lock().unwrap();
        server.state = data.into();
        server.playing = snapshot.accepts_input();
        if !server.playing
            && let Some(s) = server.seat.as_mut()
        {
            s.controls = Controls::default();
        }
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
        server.state = serde_json::to_vec(&Snapshot::default())?.into();
        server.playing = false;
        if let Some(s) = server.seat.as_mut() {
            s.controls = Controls::default();
            s.ready = false;
        }
        Ok(())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let mut server = self.shared.lock().unwrap();
        server.closed = true;
        if let Some(s) = server.seat.take() {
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
    let id = {
        let mut server = shared.lock().unwrap();
        if server.closed || server.seat.is_some() {
            drop(server);
            s.write_all(b"BUSY")?;
            return Ok(());
        }
        server.next += 1;
        let id = server.next;
        server.seat = Some(Seat {
            id,
            ready: false,
            controls: Controls::default(),
            stream: s.try_clone()?,
        });
        id
    };
    let result = run_session(shared, s, id);
    let _ = s.shutdown(Shutdown::Both);
    let mut server = shared.lock().unwrap();
    if server.seat.as_ref().is_some_and(|p| p.id == id) {
        server.seat = None;
        server.playing = false;
        server.state = serde_json::to_vec(&Snapshot::default())?.into();
    }
    result
}

fn run_session(shared: &Shared, s: &mut TcpStream, id: u64) -> io::Result<()> {
    s.write_all(b"JOIN")?;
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
        if cmd.epoch != epoch || !cmd.ready {
            if began.elapsed() > LOAD_TIMEOUT {
                return Err(bad("Guest took too long to load"));
            }
            if let Some(p) = server.seat.as_mut() {
                p.controls = Controls::default();
                p.ready = false;
            }
            continue;
        }
        began = now;
        let playing = server.playing;
        let Some(p) = server.seat.as_mut().filter(|p| p.id == id) else {
            return Ok(());
        };
        p.ready = true;
        if playing {
            p.controls.accept(cmd.input, now);
        }
    }
}

fn write_world(shared: &Shared, s: &mut TcpStream, id: u64) -> io::Result<()> {
    let mut epoch = 0;
    loop {
        let (version, save, state) = {
            let server = shared.lock().unwrap();
            if server.closed || server.seat.as_ref().is_none_or(|p| p.id != id) {
                return Ok(());
            }
            (server.epoch, server.save.clone(), server.state.clone())
        };
        if version != epoch {
            s.set_write_timeout(Some(LOAD_TIMEOUT))?;
            packet(s, CHECKPOINT, version, &save)?;
            s.set_write_timeout(Some(TIMEOUT))?;
            epoch = version;
        }
        packet(s, WORLD, epoch, &state)?;
        thread::sleep(TICK);
    }
}

#[derive(Default)]
struct Remote {
    epoch: u32,
    checkpoint: Option<Vec<u8>>,
    world: Option<Arc<Snapshot>>,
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
    remote: Arc<Mutex<Remote>>,
    live: Arc<AtomicBool>,
    stream: TcpStream,
}

impl Client {
    pub fn connect(invite: &Invite, local: Ipv4Addr) -> io::Result<(Self, u32, Vec<u8>)> {
        let port = if invite.ip.is_loopback() && local.is_loopback() {
            std::env::var("PARAGON_LOBBY_PORT")
                .ok()
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|&p| p >= 1024)
                .unwrap_or(PORT)
        } else {
            PORT
        };
        Self::open(invite, local, port)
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
            return Err(bad("The companion seat is already occupied"));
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

    pub fn poll(&self) -> GuestUpdate {
        if !self.live.load(Ordering::Acquire) {
            return GuestUpdate::Offline;
        }
        let mut remote = self.remote.lock().unwrap();
        if let Some(save) = remote.checkpoint.take() {
            return GuestUpdate::Checkpoint(remote.epoch, save);
        }
        if remote.received.is_none_or(|at| at.elapsed() > Duration::from_secs(1)) {
            return GuestUpdate::Loading;
        }
        remote.world.clone().map_or(GuestUpdate::Loading, GuestUpdate::World)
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
            WORLD => {
                let snapshot: Snapshot = serde_json::from_slice(&read_vec(s, SNAP_LIMIT)?)?;
                let mut state = remote.lock().unwrap();
                if epoch != state.epoch || !snapshot.valid() {
                    return Err(bad("Invalid snapshot"));
                }
                state.world = Some(Arc::new(snapshot));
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
                epoch: state.input_epoch,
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
    fn bounded_framing_rejects_bad_saves_and_oversized_input() {
        assert!(!save_valid(&[0; 32]));
        assert!(read_vec(&mut (1000000u32.to_be_bytes().as_slice()), INPUT_LIMIT).is_err());
        assert!(read_vec(&mut (&[0u8; 4][..]), SNAP_LIMIT).is_err());
    }

    #[test]
    fn targeting_and_character_actions_fit_the_input_frame() {
        let mut cmd = Command {
            epoch: u32::MAX,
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
        assert!(serde_json::to_vec(&state).unwrap().len() <= SNAP_LIMIT);
    }

    #[test]
    fn two_native_endpoints_require_invite_and_epoch_and_reconnect() {
        let ip = Ipv4Addr::LOCALHOST;
        let invite = Invite::new(ip).unwrap();
        let listener = TcpListener::bind((ip, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut save = b"GFF V4.0PC  SAVEV1.1".to_vec();
        save.resize(8192, 0);
        let host = Host::listen(listener, invite.clone(), save.clone()).unwrap();
        assert!(Client::open(&Invite::new(ip).unwrap(), ip, port).is_err());
        let (guest, epoch, data) = Client::open(&invite, ip, port).unwrap();
        assert_eq!(save, data);
        assert!(Client::open(&invite, ip, port).is_err());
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
