use super::{Bridge, Input, Lease};
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::sync::{Semaphore, oneshot};
use tokio::time::{MissedTickBehavior, interval, timeout};

pub const PORT: u16 = 39771;

#[derive(Clone)]
struct Lobby {
    key: Arc<str>,
    bridge: Bridge,
    waiting: Arc<Semaphore>,
}

/// The server is loopback-only. A private HTTPS reverse proxy provides transport security.
/// Dropping the host ends the listener and all outstanding connections.
pub struct Host {
    bridge: Bridge,
    _stop: oneshot::Sender<()>,
}

impl Host {
    pub fn start(key: String, html: &'static str) -> io::Result<Self> {
        if key.len() != 64 || !key.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a 64-character lowercase hex invite",
            ));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT))?;
        listener.set_nonblocking(true)?;
        let bridge = Bridge::default();
        let lobby = Lobby {
            key: key.into(),
            bridge: bridge.clone(),
            waiting: Arc::new(Semaphore::new(4)),
        };
        let router = Router::new()
            .route("/", get(move || async move {
                ([
                    ("cache-control", "no-store"),
                    ("referrer-policy", "no-referrer"),
                    ("x-content-type-options", "nosniff"),
                    ("content-security-policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src blob: data:; connect-src 'self' wss: ws://127.0.0.1:39771 ws://localhost:39771; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"),
                ], Html(html))
            }))
            .route("/ws", get(upgrade))
            .with_state(lobby);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let listener = {
            let _context = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (stop, mut shutdown) = oneshot::channel();
        std::thread::Builder::new()
            .name("companion-host".into())
            .spawn(move || {
                runtime.block_on(async move {
                    tokio::select! {
                        _ = &mut shutdown => (),
                        result = async { axum::serve(listener, router).await } => {
                            if let Err(e) = result { eprintln!("Companion server stopped: {e}"); }
                        }
                    }
                });
            })?;
        Ok(Self { bridge, _stop: stop })
    }

    pub fn bridge(&self) -> Bridge {
        self.bridge.clone()
    }
}

// Don't compare Origin to Host here: HTTPS proxies can rewrite Host to a loopback address.
// Requests have no ambient authority (no cookies). Each socket must prove it holds the invite.
async fn upgrade(State(lobby): State<Lobby>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if let Some(origin) = headers.get("origin") {
        let origin = origin.to_str().unwrap_or_default();
        if !origin.starts_with("https://")
            && origin != format!("http://127.0.0.1:{PORT}")
            && origin != format!("http://localhost:{PORT}")
        {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let Ok(permit) = lobby.waiting.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    ws.max_frame_size(512)
        .max_message_size(512)
        .write_buffer_size(0)
        .max_write_buffer_size(1024 * 1024)
        .on_upgrade(move |mut ws| async move {
            let Ok(Some(Ok(Message::Text(text)))) = timeout(Duration::from_secs(5), ws.recv()).await else {
                return;
            };
            if !authorized(text.as_str(), &lobby.key) {
                send(
                    &mut ws,
                    Message::text(r#"{"error":"Invalid invite. Ask the host for the current link."}"#),
                )
                .await;
                return;
            }
            let Some(lease) = lobby.bridge.claim() else {
                send(
                    &mut ws,
                    Message::text(r#"{"error":"A companion is already connected."}"#),
                )
                .await;
                return;
            };
            drop(permit);
            play(&mut ws, lease).await;
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Join<'a> {
    token: &'a str,
}

fn authorized(text: &str, expected: &str) -> bool {
    serde_json::from_str::<Join<'_>>(text)
        .is_ok_and(|join| bool::from(join.token.as_bytes().ct_eq(expected.as_bytes())))
}

async fn send(ws: &mut WebSocket, message: Message) -> bool {
    matches!(timeout(Duration::from_secs(2), ws.send(message)).await, Ok(Ok(())))
}

async fn play(ws: &mut WebSocket, lease: Lease) {
    let mut tick = interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut next_status = Instant::now();
    let mut last_input = next_status;
    let mut window = next_status;
    let mut packets = 0;
    let mut unacked_at: Option<Instant> = None;
    loop {
        tokio::select! {
            msg = ws.recv() => {
                let Some(Ok(msg)) = msg else { break };
                let now = Instant::now();
                if now.duration_since(window) >= Duration::from_secs(1) {
                    window = now;
                    packets = 0;
                }
                packets += 1;
                if packets > 100 { break }
                match msg {
                    Message::Text(text) if text == "ack" => unacked_at = None,
                    Message::Text(text) => {
                        let Ok(input) = serde_json::from_str::<Input>(&text) else { break };
                        if lease.bridge.current(lease.id, |g| g.accept(input, now)) != Some(true) { break }
                        last_input = now;
                    }
                    Message::Ping(_) | Message::Pong(_) => (),
                    _ => break,
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                if now.duration_since(last_input) >= Duration::from_secs(5)
                    || unacked_at.is_some_and(|at| now.duration_since(at) >= Duration::from_secs(5)) {
                    break;
                }
                let Some((status, jpeg)) = lease.bridge.current(lease.id, |guest| {
                    let status = (now >= next_status).then(|| guest.status.clone());
                    let jpeg = if unacked_at.is_some() { None } else { guest.jpeg.take() };
                    (status, jpeg)
                }) else { break };
                if let Some(status) = status {
                    let Ok(json) = serde_json::to_string(&status) else { break };
                    if !send(ws, Message::text(json)).await { break }
                    next_status = now + Duration::from_millis(100);
                }
                if let Some(jpeg) = jpeg {
                    if !send(ws, Message::Binary(jpeg)).await { break }
                    unacked_at = Some(now);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn accepts_only_invites() {
    let key = "a".repeat(64);
    assert!(authorized(&format!(r#"{{"token":"{key}"}}"#), &key));
    for text in ["{}", "not json", r#"{"token":"x"}"#, r#"{"token":"x","actor":3}"#] {
        assert!(!authorized(text, &key));
    }
}
