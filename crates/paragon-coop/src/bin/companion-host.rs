//! Windows and Unix console entry point. Owns only the private Serve process that it starts.
use paragon_coop::PORT;
use std::fmt::Write;
use std::io::{self, BufRead, IsTerminal};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

const HTTPS_PORT: u16 = 8443;

fn tailscale() -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into()))
            .join("Tailscale")
            .join("tailscale.exe")
    }
    #[cfg(not(windows))]
    PathBuf::from("tailscale")
}

fn address(json: &[u8]) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|_| "Cannot read Tailscale status")?;
    let name = v["Self"]["DNSName"].as_str().unwrap_or("").trim_end_matches('.');
    if v["BackendState"] != "Running"
        || !name.ends_with(".ts.net")
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
    {
        return Err("Connect Tailscale and enable MagicDNS and HTTPS in your private network first.".to_owned());
    }
    Ok(format!("https://{name}:{HTTPS_PORT}/"))
}

fn ticket() -> Result<String, String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| "Cannot generate an invite")?;
    Ok(bytes.iter().fold(String::with_capacity(64), |mut key, b| {
        write!(key, "{b:02x}").unwrap();
        key
    }))
}

struct Proxy(Child);

impl Drop for Proxy {
    fn drop(&mut self) {
        // Foreground Serve registrations are scoped to this process. Do not reset other services.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn running(child: &mut Child) -> Result<bool, String> {
    child.try_wait().map(|state| state.is_none()).map_err(|e| e.to_string())
}

// A first launch can be waiting for HTTPS approval. Don't issue the invite until
// the CLI confirms a private route to this game's loopback listener.
#[derive(Default)]
struct Route {
    private: bool,
    matched: bool,
}

impl Route {
    fn ready(&mut self, line: &str, base: &str) -> bool {
        let line = line.trim();
        if line.starts_with("Available ") {
            self.private = line == "Available within your tailnet:";
            self.matched = false;
        } else if line.starts_with("https://") {
            self.matched = line.trim_end_matches('/') == base.trim_end_matches('/');
        }
        self.private
            && self.matched
            && line.contains("proxy")
            && line
                .trim_end_matches('/')
                .ends_with(&format!(" http://127.0.0.1:{PORT}"))
    }
}

fn start_proxy(game: &mut Child, base: &str) -> Result<Proxy, String> {
    println!("Starting a private Tailscale Serve route. Follow any HTTPS setup prompt below.");
    let child = Command::new(tailscale())
        .arg("serve")
        .arg(format!("--https={HTTPS_PORT}"))
        .arg(format!("http://127.0.0.1:{PORT}"))
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Unable to start Tailscale Serve. {e}"))?;
    let mut serve = Proxy(child);
    let stdout = serve.0.stdout.take().ok_or("Missing Tailscale output")?;
    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in io::BufReader::new(stdout).lines().map_while(Result::ok) {
            println!("{line}");
            let _ = send.send(line);
        }
    });
    let mut route = Route::default();
    let start = Instant::now();
    while running(&mut serve.0)? && running(game)? && start.elapsed() < Duration::from_secs(180) {
        match lines.recv_timeout(Duration::from_millis(250)) {
            Ok(line) if route.ready(&line, base) => return Ok(serve),
            Err(RecvTimeoutError::Disconnected) => break,
            _ => (),
        }
    }
    Err("No private route confirmed. Check Tailscale HTTPS and port 8443. Close the game before retrying.".into())
}

fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let local = match args.as_slice() {
        [] => false,
        [arg] if arg == "--local" => true,
        _ => return Err("Usage: companion-host [--local]".to_owned()),
    };
    let base = if local {
        format!("http://127.0.0.1:{PORT}/")
    } else {
        let status = Command::new(tailscale())
            .args(["status", "--json"])
            .output()
            .map_err(|_| "Install Tailscale on both PCs and sign in, or use --local to test on this PC.")?;
        address(&status.stdout)?
    };
    let endpoint = SocketAddr::from((Ipv4Addr::LOCALHOST, PORT));
    drop(
        TcpListener::bind(endpoint)
            .map_err(|_| format!("Port {PORT} is already in use. Close the other host first."))?,
    );
    let game = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(format!("paragon{}", std::env::consts::EXE_SUFFIX));
    let token = ticket()?;
    println!("Starting Paragon. Load a party with a living companion and select just your hero.");
    let mut game = Command::new(game)
        .env("PARAGON_COOP_TOKEN", &token)
        .spawn()
        .map_err(|e| format!("Cannot start the co-op build of paragon next to this launcher. {e}"))?;
    let start = Instant::now();
    while TcpStream::connect_timeout(&endpoint, Duration::from_millis(250)).is_err() {
        if !running(&mut game)? || start.elapsed() > Duration::from_secs(180) {
            return Err("Game host did not start. Check your game installation and the co-op build.".into());
        }
        std::thread::sleep(Duration::from_millis(350));
    }
    let mut proxy = if local {
        None
    } else {
        Some(start_proxy(&mut game, &base)?)
    };
    println!("\nPrivate guest link (keep this console open)\n\n{base}#{token}\n");
    println!("Press Ctrl+Shift+F12 in game to revoke the invite and continue solo.");
    while running(&mut game)? {
        std::thread::sleep(Duration::from_secs(2));
        if TcpStream::connect_timeout(&endpoint, Duration::from_millis(500)).is_err() {
            break;
        }
        if let Some(proxy) = proxy.as_mut()
            && !running(&mut proxy.0)?
        {
            return Err("Private route stopped. Revoke the invite in game and restart the host to reconnect.".into());
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Err(e) = run() {
        eprintln!("{e}");
        if io::stdin().is_terminal() {
            eprintln!("Press Enter to close.");
            let _ = io::stdin().read_line(&mut String::new());
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wait_for_the_matching_private_route() {
        let base = "https://pc.example.ts.net:8443/";
        let proxy = "|-- proxy http://127.0.0.1:39771";
        let mut route = Route::default();
        for line in [
            "Available on the internet:",
            base,
            proxy,
            "Available within your tailnet:",
            "https://other.example.ts.net:8443/",
            proxy,
            base,
            "|-- proxy http://127.0.0.1:9999",
        ] {
            assert!(!route.ready(line, base));
        }
        assert!(route.ready(proxy, base));
    }

    #[test]
    fn only_a_running_private_dns_name_makes_a_link() {
        let ok = br#"{"Self":{"DNSName":"pc.example.ts.net."},"BackendState":"Running"}"#;
        assert_eq!(address(ok).unwrap(), "https://pc.example.ts.net:8443/");
        assert!(address(br#"{"Self":{"DNSName":"pc.example.ts.net"},"BackendState":"Stopped"}"#).is_err());
        assert!(address(br#"{"Self":{"DNSName":"untrusted.invalid/?x=.ts.net"},"BackendState":"Running"}"#).is_err());
    }

    #[test]
    fn fresh_tokens_are_url_safe() {
        let one = ticket().unwrap();
        assert_eq!(one.len(), 64);
        assert!(one.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_ne!(one, ticket().unwrap());
    }
}
