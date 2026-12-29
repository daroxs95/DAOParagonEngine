//! Internet launchers bridge the game's existing authenticated localhost session
//! over one end-to-end encrypted iroh stream. No inbound public game TCP port.
//! The invite contains an ephemeral endpoint ID, a built-in relay index, and
//! the existing 32-byte session capability. An invite can never specify a URL,
//! a local network address, a path or a command. Listed lobbies publish only
//! the relay index and endpoint ID. Every join needs fresh host approval.
use super::{Invite, PORT, err};
use crate::transport::MAGIC;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, RelayProtocolVersion, RelayUrl, Watcher,
    endpoint::{Connection, Incoming, RecvStream, SendStream, presets},
};
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    runtime::{Builder, Runtime},
    sync::Semaphore,
    time::timeout,
};

pub(super) const PREFIX: &str = "DAO3:";
const ALPN: &[u8] = b"paragon/dao/native/8";
const LOBBY_ALPN: &[u8] = b"paragon/dao/lobby/8";
const LAN_PORT: u16 = 39775;
const APPROVAL: Duration = Duration::from_secs(45);
type Approve = Arc<dyn Fn(u16) -> bool + Send + Sync>;
const CONNECT: Duration = Duration::from_secs(25);
const STARTUP: Duration = Duration::from_secs(90);
const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const HELLO_SIZE: usize = MAGIC.len() + 64;

fn relays() -> Vec<RelayUrl> {
    let mut urls = RelayMode::Default.relay_map().urls::<Vec<_>>();
    urls.sort();
    urls
}

fn address_bytes(addr: &EndpointAddr) -> io::Result<[u8; 33]> {
    let urls = relays();
    let relay = addr
        .relay_urls()
        .find_map(|r| urls.iter().position(|u| r == u))
        .and_then(|i| u8::try_from(i).ok())
        .ok_or_else(|| err("No supported rendezvous relay is online"))?;
    let mut bytes = [0; 33];
    bytes[0] = relay;
    bytes[1..].copy_from_slice(addr.id.as_bytes());
    Ok(bytes)
}

fn address_from_bytes(bytes: &[u8]) -> Option<EndpointAddr> {
    let relay = relays().get(usize::from(*bytes.first()?))?.clone();
    let host = EndpointId::from_bytes(bytes[1..].try_into().ok()?).ok()?;
    Some(EndpointAddr::new(host).with_relay_url(relay))
}

fn lobby_addr(id: &str) -> io::Result<EndpointAddr> {
    let invalid = || err("Invalid lobby. Refresh the list and retry.");
    if id.len() != 44 {
        return Err(invalid());
    }
    let bytes = URL_SAFE_NO_PAD.decode(id).map_err(|_| invalid())?;
    address_from_bytes(&bytes).ok_or_else(invalid)
}

pub(super) fn valid_lobby_id(id: &str) -> bool {
    lobby_addr(id).is_ok()
}

fn lan_addr(id: &str, ip: Ipv4Addr) -> io::Result<EndpointAddr> {
    if !ip.is_private() && !ip.is_loopback() && !ip.is_link_local() {
        return Err(err("Invalid LAN host"));
    }
    let host = lobby_addr(id)?.id;
    Ok(EndpointAddr::new(host).with_ip_addr((ip, LAN_PORT).into()))
}

fn encode(addr: &EndpointAddr, invite: &Invite) -> io::Result<String> {
    let mut bytes = [0; 65];
    bytes[..33].copy_from_slice(&address_bytes(addr)?);
    for (i, dst) in bytes[33..].iter_mut().enumerate() {
        *dst = u8::from_str_radix(&invite.key[2 * i..2 * i + 2], 16).map_err(|_| err("Invalid session key"))?;
    }
    Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes)))
}

fn decode(text: &str) -> io::Result<(EndpointAddr, Invite)> {
    let invalid = || err("Paste the full DAO3 invite from this version of Host Game.");
    let code = text
        .strip_prefix(PREFIX)
        .filter(|s| s.len() == 87)
        .ok_or_else(invalid)?;
    let bytes: [u8; 65] = URL_SAFE_NO_PAD
        .decode(code)
        .map_err(|_| invalid())?
        .try_into()
        .map_err(|_| invalid())?;
    let addr = address_from_bytes(&bytes[..33]).ok_or_else(invalid)?;
    let key = bytes[33..].iter().map(|b| format!("{b:02x}")).collect();
    Ok((addr, Invite { ip: LOCAL, key }))
}

// No DNS publishing or router port mapping. A relay introduces the Internet
// endpoints. Iroh upgrades to a direct path when possible.
async fn endpoint(protocol: Option<&[u8]>) -> io::Result<Endpoint> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
        .relay_mode(RelayMode::Default)
        .min_relay_protocol_version(RelayProtocolVersion::V3);
    if protocol == Some(LOBBY_ALPN) {
        // A discovered LAN peer uses the UDP reply's actual source address
        // and a fixed port. No host-provided IP, URL or port is accepted.
        builder = builder
            .bind_addr((Ipv4Addr::UNSPECIFIED, LAN_PORT))
            .map_err(io::Error::other)?;
    }
    if let Some(alpn) = protocol {
        builder = builder.alpns(vec![alpn.to_vec()]);
    }
    let endpoint = builder
        .bind()
        .await
        .map_err(|_| err("Could not start internet multiplayer."))?;
    if protocol == Some(LOBBY_ALPN) {
        // LAN hosts can still serve nearby games when the relays are offline.
        let _ = timeout(Duration::from_secs(8), endpoint.online()).await;
    } else {
        timeout(CONNECT, endpoint.online())
            .await
            .map_err(|_| err("Could not reach an internet relay. Check your connection and firewall, then retry."))?;
    }
    Ok(endpoint)
}

fn runtime() -> io::Result<Runtime> {
    Builder::new_multi_thread().worker_threads(2).enable_all().build()
}

/// Owned for the entire child process lifetime. Closing a launcher tears down
/// the endpoint, its session tasks and any remaining loopback sockets.
pub(super) struct Session {
    endpoint: Endpoint,
    runtime: Runtime,
    lobby_relay: Option<RelayUrl>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.runtime.block_on(self.endpoint.close());
    }
}

impl Session {
    pub(super) fn host(invite: &Invite) -> io::Result<(Self, String)> {
        println!("Starting a private internet session...");
        let runtime = runtime()?;
        let endpoint = runtime.block_on(endpoint(Some(ALPN)))?;
        let code = encode(&endpoint.addr(), invite)?;
        runtime.spawn(serve(endpoint.clone(), invite.clone(), PORT));
        Ok((
            Self {
                endpoint,
                runtime,
                lobby_relay: None,
            },
            code,
        ))
    }

    pub(super) fn join(code: &str) -> io::Result<(Self, Invite)> {
        let (addr, invite) = decode(code)?;
        println!("Connecting to Player 1...");
        let runtime = runtime()?;
        let endpoint = runtime.block_on(endpoint(None))?;
        let local = runtime
            .block_on(TcpListener::bind((LOCAL, PORT)))
            .map_err(|_| err("Close any other local host or join launcher and retry."))?;
        let peer = runtime.block_on(dial(&endpoint, addr, &invite))?;
        Ok(Self::start_guest(endpoint, runtime, local, peer, invite))
    }

    pub(super) fn lobby(invite: &Invite, approve: Approve) -> io::Result<(Self, String)> {
        let runtime = runtime()?;
        // A public endpoint must not offer the invitation-based protocol.
        let endpoint = runtime.block_on(endpoint(Some(LOBBY_ALPN)))?;
        // LAN-only IDs use an in-range relay slot for the fixed-width public
        // format. They are never published to the public directory.
        let (bytes, lobby_relay) = if let Ok(bytes) = address_bytes(&endpoint.addr()) {
            let relay = relays().get(usize::from(bytes[0])).cloned();
            (bytes, relay)
        } else {
            let mut bytes = [0; 33];
            bytes[1..].copy_from_slice(endpoint.id().as_bytes());
            (bytes, None)
        };
        let id = URL_SAFE_NO_PAD.encode(bytes);
        runtime.spawn(serve_lobby(endpoint.clone(), invite.clone(), PORT, approve));
        Ok((
            Self {
                endpoint,
                runtime,
                lobby_relay,
            },
            id,
        ))
    }

    pub(super) fn online_ready(&self) -> bool {
        self.lobby_relay.as_ref().is_some_and(|url| {
            self.endpoint
                .home_relay_status()
                .get()
                .into_iter()
                .any(|relay| relay.is_connected() && relay.url() == url)
        })
    }

    pub(super) fn request(id: &str, show: impl FnOnce(u16)) -> io::Result<(Self, Invite, u16)> {
        Self::request_at(lobby_addr(id)?, show)
    }

    pub(super) fn request_lan(id: &str, ip: Ipv4Addr, show: impl FnOnce(u16)) -> io::Result<(Self, Invite, u16)> {
        Self::request_at(lan_addr(id, ip)?, show)
    }

    fn request_at(addr: EndpointAddr, show: impl FnOnce(u16)) -> io::Result<(Self, Invite, u16)> {
        let runtime = runtime()?;
        let local = runtime.block_on(TcpListener::bind((LOCAL, 0)))?;
        let port = local.local_addr()?.port();
        let endpoint = if addr.relay_urls().next().is_some() {
            runtime.block_on(endpoint(None))?
        } else {
            runtime.block_on(async {
                Endpoint::builder(presets::Minimal)
                    .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
                    .relay_mode(RelayMode::Disabled)
                    .bind()
                    .await
                    .map_err(|_| err("Could not start LAN multiplayer."))
            })?
        };
        let (peer, invite) = runtime.block_on(request_seat(&endpoint, addr, show))?;
        let (session, invite) = Self::start_guest(endpoint, runtime, local, peer, invite);
        Ok((session, invite, port))
    }

    fn start_guest(
        endpoint: Endpoint,
        runtime: Runtime,
        local: TcpListener,
        peer: Link,
        invite: Invite,
    ) -> (Self, Invite) {
        let auth = invite.clone();
        runtime.spawn(async move {
            if let Err(e) = guest_bridge(local, peer, &auth).await {
                eprintln!("Guest connection closed. {e}");
            }
        });
        (
            Self {
                endpoint,
                runtime,
                lobby_relay: None,
            },
            invite,
        )
    }
}

struct Link {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
}

async fn dial(endpoint: &Endpoint, addr: EndpointAddr, invite: &Invite) -> io::Result<Link> {
    timeout(CONNECT, async {
        let connection = endpoint
            .connect(addr, ALPN)
            .await
            .map_err(|_| err("Cannot reach the host. Check that the host is still playing and both builds match."))?;
        let (mut send, mut recv) = connection.open_bi().await.map_err(io::Error::other)?;
        send.write_all(invite.key.as_bytes()).await.map_err(io::Error::other)?;
        let mut reply = [0; 2];
        if recv.read_exact(&mut reply).await.is_err() || &reply != b"OK" {
            return Err(err("Host declined the invite. Ask for the latest code."));
        }
        Ok(Link { connection, send, recv })
    })
    .await
    .map_err(|_| err("Connection timed out. Ask the host for a new invite."))?
}

/// The two players can compare the displayed number before accepting.
/// The number identifies the request. It is never a password or a session key.
async fn request_seat(endpoint: &Endpoint, addr: EndpointAddr, show: impl FnOnce(u16)) -> io::Result<(Link, Invite)> {
    let unavailable = || err("Lobby unavailable or busy. Refresh the list and retry.");
    let (mut link, number) = timeout(CONNECT, async {
        let connection = endpoint.connect(addr, LOBBY_ALPN).await.map_err(|_| unavailable())?;
        let (mut send, mut recv) = connection.open_bi().await.map_err(|_| unavailable())?;
        send.write_all(MAGIC).await.map_err(|_| unavailable())?;
        let mut bytes = [0; 2];
        recv.read_exact(&mut bytes).await.map_err(|_| unavailable())?;
        let number = u16::from_be_bytes(bytes);
        if !(1000..=9999).contains(&number) {
            return Err(unavailable());
        }
        Ok((Link { connection, send, recv }, number))
    })
    .await
    .map_err(|_| unavailable())??;
    show(number);
    let mut credential = [0; 64];
    timeout(APPROVAL + Duration::from_secs(5), link.recv.read_exact(&mut credential))
        .await
        .map_err(|_| err("The host did not respond."))?
        .map_err(|_| err("The host declined the request or closed the lobby."))?;
    let key = std::str::from_utf8(&credential).map_err(|_| unavailable())?;
    let invite = Invite::parse(&format!("DAO2:{LOCAL}:{key}")).map_err(|_| unavailable())?;
    Ok((link, invite))
}

async fn serve_lobby(endpoint: Endpoint, host: Invite, game_port: u16, approve: Approve) {
    // Only one approval prompt at a time. Established players retain separate connections.
    let pending = Arc::new(Semaphore::new(4));
    let seat = Arc::new(Semaphore::new(1));
    while let Some(incoming) = endpoint.accept().await {
        let Ok(permit) = pending.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let host = host.clone();
        let approve = approve.clone();
        let seat = seat.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = lobby_bridge(incoming, &host, game_port, approve, seat).await;
        });
    }
}

async fn lobby_bridge(
    incoming: Incoming,
    host: &Invite,
    game_port: u16,
    approve: Approve,
    seat: Arc<Semaphore>,
) -> io::Result<()> {
    let mut link = timeout(CONNECT, async {
        let connection = incoming.await.map_err(io::Error::other)?;
        let (send, mut recv) = connection.accept_bi().await.map_err(io::Error::other)?;
        let mut request = [0; MAGIC.len()];
        recv.read_exact(&mut request).await.map_err(io::Error::other)?;
        if &request != MAGIC {
            return Err(err("Unknown lobby request"));
        }
        Ok(Link { connection, send, recv })
    })
    .await
    .map_err(|_| err("Guest connection timed out"))??;
    let permit = seat.try_acquire_owned().map_err(|_| err("Lobby busy"))?;
    let number = 1000 + (getrandom::u32().map_err(|_| err("Cannot generate request number"))? % 9000) as u16;
    link.send
        .write_all(&number.to_be_bytes())
        .await
        .map_err(io::Error::other)?;
    // Keep ownership even while a blocking approval callback is winding down.
    // A delayed approval can never be used by a different connection.
    let (accepted, approval) = timeout(APPROVAL, tokio::task::spawn_blocking(move || (approve(number), permit)))
        .await
        .map_err(|_| err("Host approval timed out"))?
        .map_err(|_| err("Unable to request approval"))?;
    if !accepted {
        link.connection.close(0u32.into(), b"declined");
        return Err(err("Host declined the request"));
    }
    // Issue a one-connection credential. Even an approved guest cannot learn
    // the launcher's persistent localhost secret or reuse a previous approval.
    let guest = Invite::new(LOCAL)?;
    link.send
        .write_all(guest.key.as_bytes())
        .await
        .map_err(io::Error::other)?;
    forward_to_game(link, &guest, host, game_port, Some(approval)).await
}

async fn serve(endpoint: Endpoint, invite: Invite, game_port: u16) {
    // Limit incomplete handshakes. The game owns the available guest seats.
    let permits = Arc::new(Semaphore::new(4));
    while let Some(incoming) = endpoint.accept().await {
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let auth = invite.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = host_bridge(incoming, &auth, game_port).await;
        });
    }
}

fn valid_hello(hello: &[u8; HELLO_SIZE], invite: &Invite) -> bool {
    hello[..MAGIC.len()] == *MAGIC && bool::from(hello[MAGIC.len()..].ct_eq(invite.key.as_bytes()))
}

async fn host_bridge(incoming: Incoming, invite: &Invite, game_port: u16) -> io::Result<()> {
    let peer = timeout(CONNECT, async {
        let connection = incoming.await.map_err(io::Error::other)?;
        let (mut send, mut recv) = connection.accept_bi().await.map_err(io::Error::other)?;
        let mut key = [0; 64];
        recv.read_exact(&mut key).await.map_err(io::Error::other)?;
        if !bool::from(key.ct_eq(invite.key.as_bytes())) {
            return Err(err("Invalid invite"));
        }
        send.write_all(b"OK").await.map_err(io::Error::other)?;
        Ok(Link { connection, send, recv })
    })
    .await
    .map_err(|_| err("Guest connection timed out"))??;
    forward_to_game(peer, invite, invite, game_port, None).await
}

async fn forward_to_game(
    mut peer: Link,
    guest: &Invite,
    host: &Invite,
    game_port: u16,
    approval: Option<tokio::sync::OwnedSemaphorePermit>,
) -> io::Result<()> {
    use tokio::io::AsyncWriteExt;
    // Do not open the game socket before validating both the invite and a
    // complete native greeting. The game checks the greeting again.
    let mut hello = [0; HELLO_SIZE];
    timeout(STARTUP, peer.recv.read_exact(&mut hello))
        .await
        .map_err(|_| err("Guest did not start"))?
        .map_err(io::Error::other)?;
    if !valid_hello(&hello, guest) {
        return Err(err("Wrong version or session"));
    }
    hello[MAGIC.len()..].copy_from_slice(host.key.as_bytes());
    let mut game = TcpStream::connect((LOCAL, game_port)).await?;
    game.set_nodelay(true)?;
    game.write_all(&hello).await?;
    drop(approval);
    pump(game, peer).await
}

async fn guest_bridge(listener: TcpListener, mut peer: Link, invite: &Invite) -> io::Result<()> {
    let (game, hello) = timeout(STARTUP, async {
        loop {
            let (mut game, _) = listener.accept().await?;
            let mut hello = [0; HELLO_SIZE];
            if matches!(
                timeout(Duration::from_secs(3), game.read_exact(&mut hello)).await,
                Ok(Ok(_))
            ) && valid_hello(&hello, invite)
            {
                return Ok::<_, io::Error>((game, hello));
            }
        }
    })
    .await
    .map_err(|_| err("The local game did not connect"))??;
    drop(listener);
    game.set_nodelay(true)?;
    peer.send.write_all(&hello).await.map_err(io::Error::other)?;
    pump(game, peer).await
}

async fn pump(game: TcpStream, mut peer: Link) -> io::Result<()> {
    let (mut read, mut write) = game.into_split();
    // Closing either game must release both directions and the host's seat.
    let result = tokio::select! {
        r = tokio::io::copy(&mut read, &mut peer.send) => r,
        r = tokio::io::copy(&mut peer.recv, &mut write) => r,
    };
    peer.connection.close(0u32.into(), b"session closed");
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Client, GuestUpdate, Host, Input, Snapshot, Unit};
    use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
    use std::time::Instant;

    #[test]
    fn invite_is_bound_to_an_endpoint_and_builtin_relay() {
        let invite = Invite::new(LOCAL).unwrap();
        let host = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let addr = EndpointAddr::new(host).with_relay_url(relays()[0].clone());
        let code = encode(&addr, &invite).unwrap();
        let (parsed, local) = decode(&code).unwrap();
        assert_eq!(parsed, addr);
        assert!(local.key == invite.key && local.ip == LOCAL);
        assert!(decode(&code[1..]).is_err());
        assert!(decode(&format!("{code}x")).is_err());
        assert!(decode(&format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode([0xff; 65]))).is_err());
        assert!(
            encode(
                &EndpointAddr::new(host).with_relay_url("https://example.com/".parse().unwrap()),
                &invite
            )
            .is_err()
        );
        assert!(!valid_hello(&[0; HELLO_SIZE], &invite));
    }

    #[test]
    fn public_lobby_address_excludes_secrets_and_lan_routes_are_local_only() {
        let host = iroh::SecretKey::from_bytes(&[8; 32]).public();
        let addr = EndpointAddr::new(host).with_relay_url(relays()[0].clone());
        let id = URL_SAFE_NO_PAD.encode(address_bytes(&addr).unwrap());
        assert_eq!(id.len(), 44);
        assert!(valid_lobby_id(&id));
        assert_eq!(lobby_addr(&id).unwrap(), addr);
        assert!(!valid_lobby_id(&encode(&addr, &Invite::new(LOCAL).unwrap()).unwrap()));
        assert!(!valid_lobby_id(&id[1..]));
        assert!(!valid_lobby_id(&URL_SAFE_NO_PAD.encode([0xff; 33])));
        assert!(!valid_lobby_id(&"/".repeat(44)));
        assert!(decode(&id).is_err());
        assert!(lan_addr(&id, Ipv4Addr::new(203, 0, 113, 1)).is_err());
        assert!(lan_addr(&id, Ipv4Addr::BROADCAST).is_err());
        for ip in [LOCAL, Ipv4Addr::new(192, 168, 0, 20)] {
            let local = lan_addr(&id, ip).unwrap();
            assert_eq!(local, EndpointAddr::new(host).with_ip_addr((ip, LAN_PORT).into()));
            assert!(local.relay_urls().next().is_none());
        }
    }

    async fn test_endpoint(protocol: Option<&[u8]>, relay: bool) -> io::Result<Endpoint> {
        let mut builder = Endpoint::builder(presets::Minimal)
            .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
            .clear_ip_transports();
        if let Some(alpn) = protocol {
            builder = builder.alpns(vec![alpn.to_vec()]);
        }
        // No DNS registration in either mode. The online test has no direct
        // sockets and must exchange all traffic over encrypted relay paths.
        builder = if relay {
            builder
                .relay_mode(RelayMode::Default)
                .min_relay_protocol_version(RelayProtocolVersion::V3)
        } else {
            builder
                .relay_mode(RelayMode::Disabled)
                .bind_addr("127.0.0.1:0")
                .map_err(io::Error::other)?
        };
        let ep = builder.bind().await.map_err(io::Error::other)?;
        if relay {
            timeout(CONNECT, ep.online())
                .await
                .map_err(|_| err("Test endpoint could not reach a relay"))?;
        }
        Ok(ep)
    }

    fn eventually(mut ready: impl FnMut() -> bool) {
        let started = Instant::now();
        while !ready() {
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "Timed out waiting for game data"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn roundtrip(relay: bool, lobby: bool) -> io::Result<()> {
        let runtime = runtime()?;
        let invite = Invite::new(LOCAL)?;
        let game = std::net::TcpListener::bind((LOCAL, 0))?;
        let port = game.local_addr()?.port();
        let mut payload = b"GFF V4.0PC  SAVEV1.1".to_vec();
        payload.resize(if relay { 8192 } else { 9 * 1024 * 1024 }, 0x4d);
        let host = Host::listen(game, invite.clone(), payload.clone())?;
        let prompts = Arc::new(AtomicUsize::new(0));
        let latest = Arc::new(AtomicU16::new(0));
        let (server, guest, addr) = runtime.block_on(async {
            let protocol = if lobby { LOBBY_ALPN } else { ALPN };
            let (server, guest) = tokio::try_join!(test_endpoint(Some(protocol), relay), test_endpoint(None, relay))?;
            let addr = match (relay, lobby) {
                (true, true) => lobby_addr(&URL_SAFE_NO_PAD.encode(address_bytes(&server.addr())?))?,
                (true, false) => decode(&encode(&server.addr(), &invite)?)?.0,
                (false, _) => EndpointAddr::new(server.id()).with_ip_addr(server.bound_sockets()[0]),
            };
            if lobby {
                let count = prompts.clone();
                let number = latest.clone();
                let approve = Arc::new(move |n| {
                    number.store(n, Ordering::SeqCst);
                    count.fetch_add(1, Ordering::SeqCst) != 0
                });
                tokio::spawn(serve_lobby(server.clone(), invite.clone(), port, approve));
            } else {
                tokio::spawn(serve(server.clone(), invite.clone(), port));
            }
            Ok::<_, io::Error>((server, guest, addr))
        })?;
        if lobby {
            // Even the correct private invite cannot bypass the lobby's prompt.
            assert!(runtime.block_on(dial(&guest, addr.clone(), &invite)).is_err());
            assert_eq!(prompts.load(Ordering::SeqCst), 0);
            assert!(runtime.block_on(request_seat(&guest, addr.clone(), |_| {})).is_err());
            assert_eq!(prompts.load(Ordering::SeqCst), 1);
        } else {
            let wrong = Invite::new(LOCAL)?;
            assert!(runtime.block_on(dial(&guest, addr.clone(), &wrong)).is_err());
        }
        assert!(!host.connected());
        let mut previous_key = String::new();
        for reconnect in 0..2 {
            let (channel, local) = if lobby {
                let mut shown = 0;
                let (link, local) = runtime.block_on(request_seat(&guest, addr.clone(), |n| shown = n))?;
                assert!((1000..=9999).contains(&shown));
                assert_eq!(shown, latest.load(Ordering::SeqCst));
                assert!(local.key != invite.key && local.key != previous_key);
                previous_key.clone_from(&local.key);
                // A second requester cannot replace an approved guest before startup.
                assert!(
                    runtime
                        .block_on(request_seat(&guest, addr.clone(), |_| panic!(
                            "Unexpected second prompt"
                        )))
                        .is_err()
                );
                assert_eq!(prompts.load(Ordering::SeqCst), reconnect as usize + 2);
                assert!(!host.connected());
                (link, local)
            } else {
                (runtime.block_on(dial(&guest, addr.clone(), &invite))?, invite.clone())
            };
            let listener = runtime.block_on(TcpListener::bind((LOCAL, 0)))?;
            let client_port = listener.local_addr()?.port();
            let auth = local.clone();
            runtime.spawn(async move {
                let _ = guest_bridge(listener, channel, &auth).await;
            });
            let (client, epoch, data) = Client::open(&local, LOCAL, client_port)?;
            assert!(data == payload);
            let state = Snapshot {
                actor: Some(11),
                units: vec![Unit {
                    id: 11,
                    hp: 5.,
                    party: true,
                    ..Default::default()
                }],
                world_ms: reconnect,
                ..Default::default()
            };
            host.publish(&state)?;
            eventually(|| matches!(client.poll(), GuestUpdate::World(s) if *s == state));
            client.submit(
                epoch,
                Some(Input {
                    x: 1.,
                    ..Default::default()
                }),
            );
            eventually(|| host.input().is_some_and(|(_, i)| i.x == 1.));
            if reconnect == 0 {
                payload[31] ^= 1;
                host.checkpoint(payload.clone())?;
                eventually(
                    || matches!(client.poll(),GuestUpdate::Checkpoint(ver, data) if ver > epoch && data == payload),
                );
            }
            drop(client);
            eventually(|| !host.connected());
        }
        runtime.block_on(async {
            tokio::join!(guest.close(), server.close());
        });
        Ok(())
    }

    #[test]
    fn encrypted_two_game_loopback_with_full_size_mock_save_and_rejoin() -> io::Result<()> {
        roundtrip(false, false)
    }

    #[test]
    #[ignore = "uses the public iroh relay with 8 KiB of synthetic data"]
    fn encrypted_relay_only_with_mock_save_and_rejoin() -> io::Result<()> {
        roundtrip(true, false)
    }

    #[test]
    fn lobby_approval_denial_busy_and_rejoin_over_loopback() -> io::Result<()> {
        roundtrip(false, true)
    }

    #[test]
    #[ignore = "uses the public iroh relay with 8 KiB of synthetic data"]
    fn lobby_approval_denial_busy_and_rejoin_over_relay() -> io::Result<()> {
        roundtrip(true, true)
    }
}
