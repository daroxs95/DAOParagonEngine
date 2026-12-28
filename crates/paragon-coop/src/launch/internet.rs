//! Internet launchers bridge the game's existing authenticated localhost session
//! over one end-to-end encrypted iroh stream. No inbound public game TCP port.
//! The invite contains an ephemeral endpoint ID, a built-in relay index, and
//! the existing 32-byte session capability. An invite can never specify a URL,
//! a local network address, a path or a command.
use super::{Invite, PORT, err};
use crate::transport::MAGIC;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, RelayProtocolVersion, RelayUrl,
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
const ALPN: &[u8] = b"paragon/dao/native/6";
const CONNECT: Duration = Duration::from_secs(25);
const STARTUP: Duration = Duration::from_secs(90);
const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const HELLO_SIZE: usize = MAGIC.len() + 64;

fn relays() -> Vec<RelayUrl> {
    let mut urls = RelayMode::Default.relay_map().urls::<Vec<_>>();
    urls.sort();
    urls
}

fn encode(addr: &EndpointAddr, invite: &Invite) -> io::Result<String> {
    let urls = relays();
    let relay = addr
        .relay_urls()
        .find_map(|r| urls.iter().position(|u| r == u))
        .and_then(|i| u8::try_from(i).ok())
        .ok_or_else(|| err("No supported rendezvous relay is online"))?;
    let mut bytes = [0; 65];
    bytes[0] = relay;
    bytes[1..33].copy_from_slice(addr.id.as_bytes());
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
    let relay = relays().get(usize::from(bytes[0])).cloned().ok_or_else(invalid)?;
    let host = EndpointId::from_bytes(bytes[1..33].try_into().unwrap()).map_err(|_| invalid())?;
    let key = bytes[33..].iter().map(|b| format!("{b:02x}")).collect();
    Ok((EndpointAddr::new(host).with_relay_url(relay), Invite { ip: LOCAL, key }))
}

// No DNS publishing or router port mapping. A relay is needed to introduce
// the two endpoints. Iroh upgrades to a direct path when possible.
async fn endpoint(host: bool) -> io::Result<Endpoint> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
        .relay_mode(RelayMode::Default)
        .min_relay_protocol_version(RelayProtocolVersion::V3);
    if host {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    let endpoint = builder
        .bind()
        .await
        .map_err(|_| err("Could not start internet multiplayer."))?;
    timeout(CONNECT, endpoint.online())
        .await
        .map_err(|_| err("Could not reach an internet relay. Check your connection and firewall, then retry."))?;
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
        let endpoint = runtime.block_on(endpoint(true))?;
        let code = encode(&endpoint.addr(), invite)?;
        runtime.spawn(serve(endpoint.clone(), invite.clone(), PORT));
        Ok((Self { endpoint, runtime }, code))
    }

    pub(super) fn join(code: &str) -> io::Result<(Self, Invite)> {
        let (addr, invite) = decode(code)?;
        println!("Connecting to Player 1...");
        let runtime = runtime()?;
        let endpoint = runtime.block_on(endpoint(false))?;
        let local = runtime
            .block_on(TcpListener::bind((LOCAL, PORT)))
            .map_err(|_| err("Close any other local host or join launcher and retry."))?;
        let peer = runtime.block_on(dial(&endpoint, addr, &invite))?;
        let auth = invite.clone();
        runtime.spawn(async move {
            if let Err(e) = guest_bridge(local, peer, &auth).await {
                eprintln!("Guest connection closed. {e}");
            }
        });
        Ok((Self { endpoint, runtime }, invite))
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

async fn serve(endpoint: Endpoint, invite: Invite, game_port: u16) {
    // Limit incomplete handshakes. The game itself owns the single guest seat.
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
    use tokio::io::AsyncWriteExt;
    let mut peer = timeout(CONNECT, async {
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
    // Do not open the game socket before validating both the invite and a
    // complete native greeting. The game checks the greeting again.
    let mut hello = [0; HELLO_SIZE];
    timeout(STARTUP, peer.recv.read_exact(&mut hello))
        .await
        .map_err(|_| err("Guest did not start"))?
        .map_err(io::Error::other)?;
    if !valid_hello(&hello, invite) {
        return Err(err("Wrong version or session"));
    }
    let mut game = TcpStream::connect((LOCAL, game_port)).await?;
    game.set_nodelay(true)?;
    game.write_all(&hello).await?;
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

    async fn test_endpoint(host: bool, relay: bool) -> io::Result<Endpoint> {
        let mut builder = Endpoint::builder(presets::Minimal)
            .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
            .clear_ip_transports();
        if host {
            builder = builder.alpns(vec![ALPN.to_vec()]);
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

    fn roundtrip(relay: bool) -> io::Result<()> {
        let runtime = runtime()?;
        let invite = Invite::new(LOCAL)?;
        let game = std::net::TcpListener::bind((LOCAL, 0))?;
        let port = game.local_addr()?.port();
        let mut payload = b"GFF V4.0PC  SAVEV1.1".to_vec();
        payload.resize(if relay { 8192 } else { 9 * 1024 * 1024 }, 0x4d);
        let host = Host::listen(game, invite.clone(), payload.clone())?;
        let (server, guest, addr) = runtime.block_on(async {
            let (server, guest) = tokio::try_join!(test_endpoint(true, relay), test_endpoint(false, relay))?;
            let addr = if relay {
                decode(&encode(&server.addr(), &invite)?)?.0
            } else {
                EndpointAddr::new(server.id()).with_ip_addr(server.bound_sockets()[0])
            };
            tokio::spawn(serve(server.clone(), invite.clone(), port));
            Ok::<_, io::Error>((server, guest, addr))
        })?;
        let wrong = Invite::new(LOCAL)?;
        assert!(runtime.block_on(dial(&guest, addr.clone(), &wrong)).is_err());
        assert!(!host.connected());
        for reconnect in 0..2 {
            let channel = runtime.block_on(dial(&guest, addr.clone(), &invite))?;
            let listener = runtime.block_on(TcpListener::bind((LOCAL, 0)))?;
            let client_port = listener.local_addr()?.port();
            let auth = invite.clone();
            runtime.spawn(async move {
                let _ = guest_bridge(listener, channel, &auth).await;
            });
            let (client, epoch, data) = Client::open(&invite, LOCAL, client_port)?;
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
        roundtrip(false)
    }

    #[test]
    #[ignore = "uses the public iroh relay with 8 KiB of synthetic data"]
    fn encrypted_relay_only_with_mock_save_and_rejoin() -> io::Result<()> {
        roundtrip(true)
    }
}
