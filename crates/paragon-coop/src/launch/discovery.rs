//! Discover public iroh addresses only. Joining always needs a separate, live host approval.
//! The Worker lease token never appears in search results, a game save or a LAN packet.
use super::{err, internet::valid_lobby_id};
use reqwest::{Client, Url};
use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;
use tokio::{
    net::UdpSocket,
    runtime::{Builder, Runtime},
    sync::watch,
    time::{Instant, sleep, timeout_at},
};

const PORT: u16 = 39773;
// At least as long as a reply (44 bytes). Never echo requests or proxy a destination.
const PROBE: &[u8] = b"DAO Paragon / lobby discovery / native-v7 / find";
const LAN_WAIT: Duration = Duration::from_millis(650);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const RENEW: Duration = Duration::from_secs(18);
const MAX_LOBBIES: usize = 128;
const MAX_BODY: usize = 12 * 1024;
const UNAVAILABLE: &str = "The online lobby list is unavailable. Try again.";
static BROWSER_ONLINE: AtomicBool = AtomicBool::new(false);

fn targets() -> [SocketAddrV4; 2] {
    [
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, PORT),
        SocketAddrV4::new(Ipv4Addr::BROADCAST, PORT),
    ]
}

fn runtime() -> io::Result<Runtime> {
    Builder::new_current_thread().enable_all().build()
}

const CONFIG_FILE: &str = "paragon-lobby.json";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LobbyConfig {
    directory_url: String,
}

fn configured_url() -> io::Result<Option<Url>> {
    // The title menu, shortcuts and standalone helpers can all have different
    // working directories. Always read the file beside the running helper.
    let exe = std::env::current_exe()?;
    let override_url = std::env::var("PARAGON_LOBBY_DIRECTORY").ok();
    load_directory(&exe, override_url.as_deref())
}

fn load_directory(exe: &Path, override_url: Option<&str>) -> io::Result<Option<Url>> {
    if let Some(base) = override_url {
        return directory_url(base.trim());
    }
    let file = match std::fs::File::open(exe.with_file_name(CONFIG_FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    const LIMIT: u64 = 4096;
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(err("paragon-lobby.json is too large."));
    }
    // Accept a UTF-8 byte order mark from Windows text editors.
    let config: LobbyConfig = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| err("Check the directory_url field in paragon-lobby.json."))?;
    directory_url(config.directory_url.trim())
}

fn directory_url(base: &str) -> io::Result<Option<Url>> {
    if base.is_empty() {
        return Ok(None);
    }
    let invalid = || err("Check the configured lobby directory.");
    let mut url = Url::parse(base).map_err(|_| invalid())?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if !(url.scheme() == "https" || url.scheme() == "http" && local)
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(invalid());
    }
    url.set_path("/v1/lobbies");
    Ok(Some(url))
}

struct Directory {
    url: Url,
    client: Client,
}

impl Directory {
    fn new(url: Url) -> io::Result<Self> {
        // The launchers build with iroh's tls-ring backend. Installing it once
        // allows reqwest to use the same provider in the standalone search helper.
        #[expect(deprecated, reason = "The pinned ring backend has no post-quantum TLS support")]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| err(UNAVAILABLE))?;
        Ok(Self { url, client })
    }

    async fn search(&self) -> io::Result<Vec<String>> {
        let mut response = self
            .client
            .get(self.url.clone())
            .send()
            .await
            .map_err(|_| err(UNAVAILABLE))?;
        if response.status() != reqwest::StatusCode::OK
            || response.content_length().is_some_and(|len| len > MAX_BODY as u64)
        {
            return Err(err(UNAVAILABLE));
        }
        let mut body = Vec::new();
        while let Some(bytes) = response.chunk().await.map_err(|_| err(UNAVAILABLE))? {
            if bytes.len() > MAX_BODY - body.len() {
                return Err(err(UNAVAILABLE));
            }
            body.extend_from_slice(&bytes);
        }
        let mut results: Vec<String> = serde_json::from_slice(&body).map_err(|_| err(UNAVAILABLE))?;
        if results.len() > MAX_LOBBIES {
            return Err(err(UNAVAILABLE));
        }
        results.retain(|id| id.len() == 44 && valid_lobby_id(id));
        Ok(results)
    }

    async fn update(&self, id: &str, owner: &str, open: bool) -> bool {
        let body = serde_json::json!({ "id": id, "owner": owner, "open": open });
        self.client
            .post(self.url.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .is_ok_and(|r| r.status() == reqwest::StatusCode::OK)
    }
}

fn local_peer(from: SocketAddr) -> bool {
    matches!(from, SocketAddr::V4(v) if v.ip().is_loopback() || v.ip().is_private() || v.ip().is_link_local())
}

async fn respond(socket: UdpSocket, id: String, open: watch::Receiver<bool>) {
    let mut buf = [0; PROBE.len() + 1];
    loop {
        let Ok((len, peer)) = socket.recv_from(&mut buf).await else {
            // Windows can return an error for an oversized datagram or a closed peer.
            sleep(Duration::from_millis(25)).await;
            continue;
        };
        if &buf[..len] == PROBE && local_peer(peer) && *open.borrow() {
            let _ = socket.send_to(id.as_bytes(), peer).await;
        }
    }
}

async fn lan(targets: &[SocketAddrV4], wanted: Option<&str>) -> io::Result<Vec<(String, Ipv4Addr)>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    socket.set_ttl(1)?;
    let _ = socket.set_broadcast(true);
    let deadline = Instant::now() + LAN_WAIT;
    let mut sent = false;
    for &target in targets {
        sent |= matches!(timeout_at(deadline, socket.send_to(PROBE, target)).await, Ok(Ok(_)));
    }
    if !sent {
        return Err(err("Local network discovery is unavailable."));
    }
    let mut ids: Vec<(String, Ipv4Addr)> = Vec::new();
    let mut buf = [0; 45];
    // Both the clock and the packet count bound work on a noisy network.
    for _ in 0..MAX_LOBBIES * 3 {
        let Ok(packet) = timeout_at(deadline, socket.recv_from(&mut buf)).await else {
            break;
        };
        let Ok((44, SocketAddr::V4(from))) = packet else {
            continue;
        };
        if local_peer(SocketAddr::V4(from))
            && targets.iter().any(|target| target.port() == from.port())
            && let Ok(id) = std::str::from_utf8(&buf[..44])
            && wanted.is_none_or(|target| id == target)
            && valid_lobby_id(id)
            && !ids.iter().any(|(known, _)| known == id)
        {
            // The address comes from the socket. A payload cannot choose an IP or port.
            ids.push((id.to_owned(), *from.ip()));
            if wanted.is_some() || ids.len() == MAX_LOBBIES {
                break;
            }
        }
    }
    Ok(ids)
}

pub(super) fn lan_address(id: &str) -> Option<Ipv4Addr> {
    if !valid_lobby_id(id) {
        return None;
    }
    let mut peers = runtime().ok()?.block_on(lan(&targets(), Some(id))).ok()?;
    peers.pop().map(|(_, ip)| ip)
}

async fn search(url: Option<Url>, targets: &[SocketAddrV4]) -> io::Result<Vec<String>> {
    let local = async { Ok::<Vec<_>, io::Error>(lan(targets, None).await?.into_iter().map(|(id, _)| id).collect()) };
    let Some(url) = url else { return local.await };
    let (nearby, online) = tokio::join!(local, async { Directory::new(url)?.search().await });
    BROWSER_ONLINE.store(online.is_ok(), Ordering::Release);
    let mut ids = nearby.unwrap_or_default();
    match online {
        Ok(results) => ids.extend(results),
        Err(e) if ids.is_empty() => return Err(e),
        Err(_) => {}
    }
    ids.sort_unstable();
    ids.dedup();
    ids.truncate(MAX_LOBBIES);
    Ok(ids)
}

pub(super) fn browse() -> io::Result<Vec<String>> {
    BROWSER_ONLINE.store(false, Ordering::Release);
    let rt = runtime()?;
    let result = rt.block_on(search(configured_url()?, &targets()));
    rt.shutdown_timeout(Duration::from_millis(100));
    result
}

pub(super) fn browser_online() -> bool {
    BROWSER_ONLINE.load(Ordering::Acquire)
}

/// One lease per hosted game. An unclean process exit expires at the directory in 60 seconds.
pub(super) struct Listing {
    open: Option<watch::Sender<bool>>,
    online: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Listing {
    pub(super) fn start(id: &str, online_ready: bool) -> io::Result<Self> {
        let url = if online_ready { configured_url()? } else { None };
        Self::start_at(id, url, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT))
    }

    fn start_at(id: &str, url: Option<Url>, bind: SocketAddrV4) -> io::Result<Self> {
        if !valid_lobby_id(id) {
            return Err(err("Invalid lobby address."));
        }
        let mut secret = [0; 32];
        getrandom::fill(&mut secret).map_err(|_| err("Could not register the lobby."))?;
        let owner: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let rt = runtime()?;
        let (open, mut changes) = watch::channel(true);
        let socket = rt.block_on(UdpSocket::bind(bind)).ok();
        let directory = url.and_then(|url| Directory::new(url).ok());
        let registered = directory
            .as_ref()
            .is_some_and(|d| rt.block_on(d.update(id, &owner, true)));
        if let Some(socket) = socket {
            rt.spawn(respond(socket, id.to_owned(), changes.clone()));
        } else if !registered {
            return Err(err("Could not list this lobby online or on your local network."));
        }
        let online = Arc::new(AtomicBool::new(registered));
        let status = online.clone();
        let id = id.to_owned();
        let worker = thread::Builder::new().name("lobby-listing".into()).spawn(move || {
            rt.block_on(async move {
                let mut visible = true;
                let mut need_close = directory.is_some();
                loop {
                    tokio::select! {
                        changed = changes.changed() => {
                            if changed.is_err() { break; }
                            visible = *changes.borrow_and_update();
                        }
                        _ = sleep(RENEW), if visible || need_close => {}
                    }
                    if let Some(directory) = &directory {
                        let updated = directory.update(&id, &owner, visible).await;
                        need_close = visible || !updated;
                        status.store(visible && updated, Ordering::Release);
                    }
                }
                if need_close && let Some(directory) = &directory {
                    directory.update(&id, &owner, false).await;
                }
            });
            rt.shutdown_timeout(Duration::from_millis(100));
        })?;
        Ok(Self {
            open: Some(open),
            online,
            worker: Some(worker),
        })
    }

    pub(super) fn set_open(&self, open: bool) {
        if let Some(signal) = &self.open {
            signal.send_if_modified(|old| std::mem::replace(old, open) != open);
        }
    }

    pub(super) fn online(&self) -> bool {
        self.online.load(Ordering::Acquire) && self.open.as_ref().is_some_and(|s| *s.borrow())
    }
}

impl Drop for Listing {
    fn drop(&mut self) {
        self.set_open(false);
        drop(self.open.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn public_id() -> String {
        let mut bytes = [0; 33];
        bytes[1..].copy_from_slice(iroh::SecretKey::from_bytes(&[11; 32]).public().as_bytes());
        URL_SAFE_NO_PAD.encode(bytes)
    }

    #[test]
    fn both_helpers_reread_the_config_next_to_the_executable() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("paragon-config-{:016x}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir)?;
        let host = dir.join("companion-host.exe");
        let join = dir.join("companion-join.exe");
        let file = dir.join(CONFIG_FILE);
        assert!(load_directory(&host, None)?.is_none());
        std::fs::write(&file, "\u{feff}{\"directory_url\":\" https://one.example \"}\r\n")?;
        for exe in [&host, &join] {
            assert_eq!(
                load_directory(exe, None)?.unwrap().as_str(),
                "https://one.example/v1/lobbies"
            );
        }
        std::fs::write(&file, r#"{"directory_url":"https://two.example"}"#)?;
        assert_eq!(load_directory(&join, None)?.unwrap().host_str(), Some("two.example"));
        assert!(load_directory(&host, Some(" "))?.is_none());
        assert_eq!(
            load_directory(&host, Some("https://override.example"))?
                .unwrap()
                .host_str(),
            Some("override.example")
        );
        std::fs::write(&file, r#"{"directory_url":""}"#)?;
        assert!(load_directory(&join, None)?.is_none());
        for invalid in [
            "{",
            "{}",
            r#"{"directory_url":"http://insecure.example"}"#,
            r#"{"directory_url":"","password":"unexpected"}"#,
            &" ".repeat(4097),
        ] {
            std::fs::write(&file, invalid)?;
            assert!(load_directory(&host, None).is_err());
        }
        std::fs::remove_file(file)?;
        std::fs::remove_dir(dir)
    }

    #[test]
    fn only_a_configured_origin_can_receive_the_lease() {
        assert!(directory_url("").unwrap().is_none());
        for origin in ["https://dir.example", "http://127.0.0.1:39774", "http://[::1]:39774/"] {
            assert_eq!(directory_url(origin).unwrap().unwrap().path(), "/v1/lobbies");
        }
        for invalid in [
            "http://dir.example",
            "http://192.168.1.1",
            "http://localhost.example",
            "https://user@dir.example",
            "https://dir.example/?token=x",
            "https://dir.example/another",
            "https://dir.example/#private",
            "file:///test",
        ] {
            assert!(directory_url(invalid).is_err());
        }
        assert!(!local_peer("203.0.113.1:39773".parse().unwrap()));
        assert!(local_peer("192.168.12.2:39773".parse().unwrap()));
        assert!(lan_address("DAO3:invite").is_none());
    }

    #[test]
    fn nearby_hosts_answer_only_the_exact_probe_while_open() -> io::Result<()> {
        runtime()?.block_on(async {
            let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let target = SocketAddrV4::new(Ipv4Addr::LOCALHOST, server.local_addr()?.port());
            let id = public_id();
            let (open, receiver) = watch::channel(true);
            tokio::spawn(respond(server, id.clone(), receiver));
            let found = lan(&[target], Some(&id)).await?;
            assert_eq!(found, [(id.clone(), Ipv4Addr::LOCALHOST)]);
            let test = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let mut packet = [0; 128];
            for (visible, request) in [(true, b"no".as_slice()), (false, PROBE)] {
                open.send_replace(visible);
                test.send_to(request, target).await?;
                assert!(
                    tokio::time::timeout(Duration::from_millis(100), test.recv_from(&mut packet))
                        .await
                        .is_err()
                );
            }
            open.send_replace(true);
            assert_eq!(lan(&[target], Some(&id)).await?.len(), 1);
            Ok(())
        })
    }

    // Serve one response per connection. Only loopback and synthetic IDs are used.
    fn mock(responses: Vec<(u16, String)>) -> (Url, mpsc::Receiver<(String, Vec<u8>)>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = directory_url(&format!("http://{}", listener.local_addr().unwrap()))
            .unwrap()
            .unwrap();
        let (send, received) = mpsc::channel();
        thread::spawn(move || {
            for (status, response) in responses {
                let (mut client, _) = listener.accept().unwrap();
                client.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
                let mut reader = BufReader::new(&client);
                let mut method = String::new();
                reader.read_line(&mut method).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                assert!(length < 512);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                send.send((method, body)).unwrap();
                let _ = write!(
                    client,
                    "HTTP/1.1 {status} Test\r\nConnection: close\r\nLocation: /redirect\r\nContent-Length: {}\r\n\r\n{response}",
                    response.len()
                );
            }
        });
        (url, received)
    }

    #[test]
    fn listing_uses_a_separate_lease_token_and_unregisters_after_reopening() -> io::Result<()> {
        let (url, calls) = mock(vec![(200, "{}".into()); 4]);
        let id = public_id();
        let listing = Listing::start_at(&id, Some(url), SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
        assert!(listing.online());
        let request = |open: bool| {
            let (line, body) = calls.recv_timeout(REQUEST_TIMEOUT).unwrap();
            assert!(line.starts_with("POST /v1/lobbies "));
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value.as_object().unwrap().len(), 3);
            assert_eq!(value["id"], id);
            assert_eq!(value["open"], open);
            value["owner"].as_str().unwrap().to_owned()
        };
        let token = request(true);
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        listing.set_open(false);
        assert!(!listing.online());
        assert_eq!(request(false), token);
        listing.set_open(true);
        assert_eq!(request(true), token);
        drop(listing);
        assert_eq!(request(false), token);
        Ok(())
    }

    #[test]
    fn browser_bounds_results_and_ignores_redirects_and_invalid_addresses() -> io::Result<()> {
        let id = public_id();
        let rows = serde_json::json!([id, id, "DAO3:invite", "https://dir.example", "bad"]);
        let (url, calls) = mock(vec![
            (200, rows.to_string()),
            (307, "[]".into()),
            (200, format!("[]{}", " ".repeat(MAX_BODY))),
            (200, serde_json::to_string(&vec![id.clone(); MAX_LOBBIES + 1])?),
        ]);
        runtime()?.block_on(async {
            let targets = [SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)];
            assert_eq!(search(Some(url.clone()), &targets).await?, [id]);
            assert!(browser_online());
            let directory = Directory::new(url)?;
            for _ in 0..3 {
                assert!(directory.search().await.is_err());
            }
            for _ in 0..4 {
                let (request, body) = calls.recv_timeout(REQUEST_TIMEOUT).unwrap();
                assert!(request.starts_with("GET /v1/lobbies "));
                assert!(body.is_empty());
            }
            Ok(())
        })
    }
}
