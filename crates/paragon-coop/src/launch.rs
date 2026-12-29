//! Console launchers start the very same windowed game on each PC. The single-PC
//! rehearsal uses two different scratch profiles, so neither save nor settings are shared.
use crate::{Invite, PORT, SAVE_NAME, SAVE_PATH, private_address};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::time::{Duration, Instant, SystemTime};

#[cfg(feature = "internet")]
mod discovery;
#[cfg(feature = "internet")]
mod internet;
pub mod lobby;

fn err(s: &str) -> io::Error {
    io::Error::other(s)
}
fn ask(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Err(err("No selection received"));
    }
    Ok(line.trim().to_owned())
}

fn active_network(peer: Option<Ipv4Addr>) -> io::Result<Ipv4Addr> {
    #[cfg(windows)]
    let binary = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into()))
        .join("Tailscale")
        .join("tailscale.exe");
    #[cfg(not(windows))]
    let binary = PathBuf::from("tailscale");
    let status = Command::new(binary)
        .args(["status", "--json"])
        .output()
        .map_err(|_| err("Connect Tailscale on both PCs first. For two games on one PC, run Test two games.cmd."))?;
    if !status.status.success() {
        return Err(err("Tailscale did not report an active private network"));
    }
    network(&serde_json::from_slice(&status.stdout)?, peer)
}
fn network(v: &serde_json::Value, peer: Option<Ipv4Addr>) -> io::Result<Ipv4Addr> {
    let ipv4 = |node: &serde_json::Value| {
        node["TailscaleIPs"].as_array()?.iter().find_map(|value| {
            let ip = value.as_str()?.parse::<Ipv4Addr>().ok()?;
            (private_address(ip) && !ip.is_loopback()).then_some(ip)
        })
    };
    let local = ipv4(&v["Self"])
        .filter(|_| v["BackendState"] == "Running")
        .ok_or_else(|| err("Connect to your Tailscale network and retry"))?;
    if let Some(ip) = peer
        && !v["Peer"]
            .as_object()
            .is_some_and(|peers| peers.values().any(|node| ipv4(node) == Some(ip)))
    {
        return Err(err("This host is not listed as a peer on your Tailscale network"));
    }
    Ok(local)
}

struct Slot {
    name: String,
    path: PathBuf,
    modified: SystemTime,
}
fn slots(profile: &Path) -> io::Result<Vec<Slot>> {
    let mut found = Vec::new();
    for hero in fs::read_dir(profile.join("Characters"))
        .map_err(|_| err("No character saves found in the Dragon Age profile"))?
        .flatten()
    {
        if !hero.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(dirs) = fs::read_dir(hero.path().join("Saves")) else {
            continue;
        };
        for dir in dirs.flatten() {
            if !dir.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let Some(path) = paragon_assets::save::slot_file(&dir.path()) else {
                continue;
            };
            let Ok(meta) = path.symlink_metadata() else { continue };
            if !meta.is_file() || meta.len() < 32 || meta.len() > 64 * 1024 * 1024 {
                continue;
            }
            let name = format!(
                "{}/{}",
                hero.file_name().to_string_lossy(),
                dir.file_name().to_string_lossy()
            );
            if name.chars().any(char::is_control) {
                continue;
            }
            found.push(Slot {
                name,
                path,
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            });
        }
    }
    found.sort_by_key(|s| std::cmp::Reverse(s.modified));
    if found.is_empty() {
        return Err(err(
            "No suitable .das saves found. Save a game with at least one companion.",
        ));
    }
    Ok(found)
}

// The pair launcher overrides these for the lifetime of the test window. The
// next launcher needs the original values even if a custom profile was used.
const PROFILE_OVERRIDES: [&str; 4] = ["PARAGON_DOCUMENTS", "PARAGON_SAVES", "PARAGON_OPTIONS", "PARAGON_SIZE"];

/// Starting from a returned title must never inherit an invite, a forced load,
/// or a path into the old launcher's soon-to-be-deleted session directory.
pub fn prepare_title_launcher(command: &mut Command) {
    restore_environment(command, |key| std::env::var_os(key));
}

fn restore_environment(command: &mut Command, read: impl Fn(&str) -> Option<std::ffi::OsString>) {
    for key in [
        "PARAGON_COOP_HOST",
        "PARAGON_COOP_JOIN",
        "PARAGON_COOP_TOKEN",
        "PARAGON_COOP_INTERFACE",
        "PARAGON_COOP_SCRATCH",
        "PARAGON_COOP_PAIR",
        "PARAGON_LOBBY_PORT",
        "PARAGON_LOBBY_CHANNEL",
        "PARAGON_LOAD",
        "PARAGON_NEW_GAME",
    ] {
        command.env_remove(key);
    }
    if read("PARAGON_COOP_SCRATCH").is_some() {
        for key in PROFILE_OVERRIDES {
            let saved = format!("PARAGON_COOP_ORIGINAL_{key}");
            command.env_remove(key).env_remove(&saved);
            if let Some(value) = read(&saved) {
                command.env(key, value);
            }
        }
    }
}

// PARAGON_OPTIONS and PARAGON_DOCUMENTS both change where the game looks for paragon.ini.
// Resolve only the install before redirecting them. Never copy the player's other settings.
fn preserve_install(game: &mut Command, read: impl Fn(&str) -> Option<std::ffi::OsString>) {
    let options = read("PARAGON_OPTIONS").map(PathBuf::from);
    if read("PARAGON_GAME").is_none_or(|v| v.is_empty())
        && let Some(dir) = paragon_assets::save::read_launcher_game_dir(options.as_deref())
    {
        game.env("PARAGON_GAME", dir);
    }
}

/// A session creates this randomly named directory itself, never a path supplied by the peer.
pub struct Scratch(PathBuf);
impl Scratch {
    pub fn create() -> io::Result<Self> {
        let id = Invite::new(Ipv4Addr::LOCALHOST)?;
        let dir = std::env::temp_dir().join(format!("Paragon-native-{}", &id.key[..24]));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    fn new(game: &mut Command, profile: &Path, source: Option<&Path>, pair: bool) -> io::Result<Self> {
        let scratch = Self::create()?;
        let dir = &scratch.0;
        let settings = dir.join("Settings");
        fs::create_dir(&settings)?;
        fs::create_dir_all(dir.join(SAVE_PATH).parent().unwrap())?;
        for file in ["AddIns.xml", "offers.xml"] {
            let original = profile.join("Settings").join(file);
            if original.is_file() {
                fs::copy(original, settings.join(file))?;
            }
        }
        let options = settings.join("DragonAge.ini");
        fs::write(&options, b"[VideoOptions]\r\nFullScreen=0\r\nVSync=1\r\n")?;
        if let Some(src) = source {
            fs::copy(src, dir.join(SAVE_PATH))?;
        }
        preserve_install(game, |key| std::env::var_os(key));
        game.env("PARAGON_DOCUMENTS", dir)
            .env("PARAGON_SAVES", dir)
            .env("PARAGON_OPTIONS", &options)
            .env("PARAGON_LOAD", SAVE_NAME)
            .env("PARAGON_COOP_SCRATCH", dir);
        if pair {
            game.env("PARAGON_SIZE", "960,540").env("PARAGON_COOP_PAIR", "1");
            if source.is_some() {
                for key in PROFILE_OVERRIDES {
                    let saved = format!("PARAGON_COOP_ORIGINAL_{key}");
                    game.env_remove(&saved);
                    if let Some(value) = std::env::var_os(key) {
                        game.env(saved, value);
                    }
                }
            }
            if source.is_none() {
                game.env("PARAGON_SOUND", "off");
            }
        }
        Ok(scratch)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if self.0.parent() == Some(std::env::temp_dir().as_path())
            && self
                .0
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("Paragon-native-"))
            && self.0.symlink_metadata().is_ok_and(|m| m.is_dir() && !m.is_symlink())
        {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn base_game() -> io::Result<Command> {
    let binary = std::env::current_exe()?.with_file_name(format!("paragon{}", std::env::consts::EXE_SUFFIX));
    if !binary.is_file() {
        return Err(err("Keep the launcher in the same folder as this build's paragon.exe"));
    }
    let mut game = Command::new(binary);
    game.env("PARAGON_NO_MODS", "1")
        .env_remove("PARAGON_GUI")
        .env_remove("PARAGON_COOP_TOKEN")
        .env_remove("PARAGON_COOP_HOST")
        .env_remove("PARAGON_COOP_JOIN")
        .env_remove("PARAGON_COOP_PAIR")
        .env_remove("PARAGON_COOP_SCRATCH")
        .env_remove("PARAGON_NEW_GAME");
    Ok(game)
}

fn run_guest(invite: &Invite, profile: &Path, pair: bool) -> io::Result<()> {
    let local = if invite.ip.is_loopback() {
        Ipv4Addr::LOCALHOST
    } else {
        active_network(Some(invite.ip))?
    };
    let mut game = base_game()?;
    let _scratch = Scratch::new(&mut game, profile, None, pair)?;
    game.env("PARAGON_COOP_JOIN", invite.code())
        .env("PARAGON_COOP_INTERFACE", local.to_string());
    if let Some(path) = std::env::var_os("PARAGON_COOP_GUEST_SCREENSHOT") {
        game.env("PARAGON_SCREENSHOT", path);
        if pair && let Some(delay) = std::env::var_os("PARAGON_COOP_GUEST_DELAY") {
            game.env("PARAGON_SCREENSHOT_DELAY", delay);
        }
    }
    if pair {
        game.env_remove("PARAGON_LOG_JSON");
    }
    game.env_remove("PARAGON_LOBBY_PORT")
        .env_remove("PARAGON_LOBBY_CHANNEL");
    println!("Starting Player 2 in a separate game window. Loading the host's session...");
    let mut child = game.spawn()?;
    if !child.wait()?.success() {
        return Err(err(
            "Player 2 could not start or lost the host. Check the invitation, installation and DLC.",
        ));
    }
    Ok(())
}

pub fn join() -> io::Result<()> {
    #[cfg(feature = "internet")]
    if let Some(mode) = std::env::args().nth(1) {
        return lobby::join_command(&mode, std::env::args().nth(2));
    }
    println!(
        "PARAGON   /   Join a native game\n\nOnly join a trusted friend. This loads their save into a temporary local game profile."
    );
    let code = ask("Paste the host's invite and press Enter > ")?;
    let profile = paragon_assets::profile_folder().ok_or_else(|| err("Cannot find the game profile"))?;
    #[cfg(feature = "internet")]
    if code.starts_with(internet::PREFIX) {
        let (_connection, invite) = internet::Session::join(&code)?;
        return run_guest(&invite, &profile, false);
    }
    let invite = Invite::parse(&code)?;
    run_guest(&invite, &profile, false)
}

fn wait_for_game(child: &mut Child, endpoint: SocketAddr) -> io::Result<()> {
    let start = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            return Err(err("The host game closed. Check the selected save and installation."));
        }
        if TcpStream::connect_timeout(&endpoint, Duration::from_millis(250)).is_ok() {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(90) {
            return Err(err(
                "Host startup timed out. Check the installation and close any other host.",
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

pub fn host() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (pair, local, preset) = match args.as_slice() {
        #[cfg(feature = "internet")]
        [flag] if flag == "--host-in-place" => return lobby::host_command(),
        [] => (false, cfg!(feature = "internet"), None),
        [flag] if flag == "--tailscale" => (false, false, None),
        [flag] if flag == "--local" => (false, true, None),
        [flag] if flag == "--pair" => (true, true, Some(1usize)),
        [flag, slot] if flag == "--pair" => (
            true,
            true,
            Some(slot.parse().map_err(|_| err("Use a positive save index"))?),
        ),
        _ => {
            return Err(err(
                "Usage: companion-host [--local | --tailscale | --pair [save number]]",
            ));
        }
    };
    let ip = if local {
        Ipv4Addr::LOCALHOST
    } else {
        active_network(None)?
    };
    let endpoint = SocketAddr::from((ip, PORT));
    drop(
        TcpListener::bind(endpoint)
            .map_err(|_| err("Another host is running or this network address is unavailable"))?,
    );
    let profile = paragon_assets::profile_folder().ok_or_else(|| err("Cannot find the game profile"))?;
    let available = slots(&profile)?;
    println!("PARAGON   /   Native companion co-op\n");
    let choice = if let Some(index) = preset {
        println!("Two windows, one PC. Temporary copies only. Quit Player 1 to finish.");
        index
    } else {
        println!("Newest saves first. Pick a save with living companions.");
        for (i, s) in available.iter().enumerate() {
            println!("  {:>3}   {}", i + 1, s.name);
        }
        println!(
            "\nYour invited player will receive a copy of the selected save and area updates.\nOnly invite someone you trust. Use a backup slot. The host can save progress."
        );
        let line = ask("Save number (Enter for latest, Ctrl+C to cancel) > ")?;
        if line.is_empty() {
            1
        } else {
            line.parse().map_err(|_| err("Enter a number from the list"))?
        }
    };
    let selected = choice
        .checked_sub(1)
        .and_then(|i| available.get(i))
        .ok_or_else(|| err("No such save"))?;
    let invite = Invite::new(ip)?;
    let mut game = base_game()?;
    #[cfg(feature = "internet")]
    let internet = args.is_empty().then(|| internet::Session::host(&invite)).transpose()?;
    let _scratch = if pair {
        Some(Scratch::new(&mut game, &profile, Some(&selected.path), true)?)
    } else {
        game.env("PARAGON_LOAD", &selected.name);
        None
    };
    println!("Opening Player 1...");
    let mut child = game.env("PARAGON_COOP_HOST", invite.code()).spawn()?;
    if let Err(error) = wait_for_game(&mut child, endpoint) {
        if child.try_wait()?.is_none() {
            eprintln!("{error} Close Player 1 to finish.");
            // Keep the temporary profile alive until the game has actually exited.
            child.wait()?;
        }
        return Err(error);
    }
    let guest = if pair {
        // Stagger initial asset indexing. The guest then receives the same save over loopback.
        std::thread::sleep(Duration::from_secs(2));
        run_guest(&invite, &profile, true)
    } else {
        #[cfg(feature = "internet")]
        let code = internet
            .as_ref()
            .map_or_else(|| invite.code(), |(_, code)| code.clone());
        #[cfg(not(feature = "internet"))]
        let code = invite.code();
        println!(
            "\nPrivate invite for Join Game\n\n{code}\n\nShare only with your friend. Keep this window open. Ctrl+Shift+F12 in game ends co-op."
        );
        Ok(())
    };
    if pair && child.try_wait()?.is_none() {
        if let Err(e) = &guest {
            eprintln!("{e}");
        }
        println!("Player 2 closed. Close the Player 1 window to finish the test.");
    }
    if !child.wait()?.success() {
        return Err(err("Host game exited with an error"));
    }
    guest
}

pub fn finish(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            let lobby = matches!(
                std::env::args().nth(1).as_deref(),
                Some("--join-in-place" | "--lobbies" | "--lobby" | "--host-in-place")
            );
            if !lobby && io::stdin().is_terminal() {
                let _ = ask("Press Enter to close. ");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_launch_keeps_the_configured_install_without_overriding_the_environment() -> io::Result<()> {
        let profile = Scratch::new(&mut Command::new("paragon"), Path::new("unused"), None, false)?;
        let settings = profile.0.join("Settings");
        let options = settings.join("DragonAge.ini");
        let install = "custom/Dragon Age Origins";
        fs::write(
            settings.join("paragon.ini"),
            format!("[Launcher]\nGameDir = {install}\n"),
        )?;
        for (explicit, expected) in [(None, Some(install)), (Some(""), Some(install)), (Some("other"), None)] {
            let mut game = Command::new("paragon");
            preserve_install(&mut game, |key| match key {
                "PARAGON_OPTIONS" => Some(options.clone().into_os_string()),
                "PARAGON_GAME" => explicit.map(Into::into),
                _ => None,
            });
            let change = game.get_envs().find(|(key, _)| *key == "PARAGON_GAME");
            assert_eq!(change.and_then(|(_, value)| value), expected.map(std::ffi::OsStr::new));
        }
        Ok(())
    }

    #[test]
    fn returning_to_multiplayer_discards_the_invite_and_scratch_profile() {
        let mut next = Command::new("companion-host");
        restore_environment(&mut next, |key| match key {
            "PARAGON_COOP_SCRATCH" | "PARAGON_SAVES" => Some("temporary".into()),
            "PARAGON_COOP_ORIGINAL_PARAGON_SAVES" => Some("original".into()),
            _ => None,
        });
        let changes: std::collections::BTreeMap<_, _> = next.get_envs().collect();
        for key in [
            "PARAGON_COOP_HOST",
            "PARAGON_LOAD",
            "PARAGON_COOP_SCRATCH",
            "PARAGON_COOP_PAIR",
            "PARAGON_OPTIONS",
            "PARAGON_DOCUMENTS",
            "PARAGON_SIZE",
            "PARAGON_COOP_ORIGINAL_PARAGON_SAVES",
        ] {
            assert_eq!(changes[std::ffi::OsStr::new(key)], None);
        }
        assert_eq!(
            changes[std::ffi::OsStr::new("PARAGON_SAVES")],
            Some(std::ffi::OsStr::new("original"))
        );
        let mut direct = Command::new("companion-host");
        restore_environment(&mut direct, |_| None);
        assert!(!direct.get_envs().any(|(key, _)| key == "PARAGON_SAVES"));
    }

    #[test]
    fn only_a_running_tailnet_with_a_known_peer_can_join() {
        let mut v = serde_json::json!({"BackendState":"Running","Self":{"TailscaleIPs":["100.95.10.1"]},"Peer":{"friend":{"TailscaleIPs":["100.95.10.2"]}}});
        assert!(network(&v, Some(Ipv4Addr::new(100, 95, 10, 2))).is_ok());
        assert!(network(&v, Some(Ipv4Addr::new(100, 95, 10, 3))).is_err());
        v["BackendState"] = "Stopped".into();
        assert!(network(&v, None).is_err());
    }
}
