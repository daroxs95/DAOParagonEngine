//! Native co-op. Both PCs run the game. The only upstream messages are companion controls.
//! A host shares one selected game with the invited player, then sends bounded state updates.

pub mod launch;
mod snapshot;
mod transport;

pub use snapshot::{Snapshot, Unit};
pub use transport::{Client, GuestUpdate, Host};

use serde::{Deserialize, Serialize};
use std::io;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

pub const PORT: u16 = 39772;
pub const SAVE_NAME: &str = "Companion/Slot_1";
pub const SAVE_PATH: &str = "Characters/Companion/Saves/Slot_1/savegame.das";
/// Includes the six-digit DLC talent IDs. The host also checks the companion's learned list.
pub const MAX_TALENT_ID: i32 = 999_999;

pub fn private_address(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    ip == Ipv4Addr::LOCALHOST || a == 100 && (64..128).contains(&b)
}

/// The IP must additionally match the machine's active Tailscale interface or a known
/// peer in the launchers. Never treat arbitrary user input as a URL, filename or command.
#[derive(Clone)]
pub struct Invite {
    pub ip: Ipv4Addr,
    key: String,
}

impl Invite {
    pub fn new(ip: Ipv4Addr) -> io::Result<Self> {
        if !private_address(ip) {
            return Err(io::Error::other("Expected a loopback or Tailscale IPv4 address"));
        }
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| io::Error::other("Cannot generate invite"))?;
        let key = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self { ip, key })
    }

    pub fn code(&self) -> String {
        format!("DAO2:{}:{}", self.ip, self.key)
    }

    pub fn parse(text: &str) -> io::Result<Self> {
        let invalid = || io::Error::other("Paste the complete native invite beginning with DAO2:");
        let (addr, key) = text
            .trim()
            .strip_prefix("DAO2:")
            .and_then(|v| v.split_once(':'))
            .ok_or_else(invalid)?;
        let ip = addr.parse().map_err(|_| invalid())?;
        if !private_address(ip)
            || key.len() != 64
            || !key.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
        {
            return Err(invalid());
        }
        Ok(Self {
            ip,
            key: key.to_owned(),
        })
    }
}

#[derive(Debug, Copy, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub seq: u32,
    pub x: f32,
    pub y: f32,
    pub yaw: f32,
    pub zoom: f32,
    pub attack: bool,
    pub next: bool,
    /// One-based party-bar slot (F1 to F4), never an object ID.
    pub companion: Option<u8>,
    pub cycle_enemy: bool,
    pub ability: bool,
    pub slot: Option<u8>,
    /// A spell or talent from the book, never a command, caster, item or target.
    pub talent: Option<i32>,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            seq: 0,
            x: 0.,
            y: 0.,
            yaw: 0.,
            zoom: 7.,
            attack: false,
            next: false,
            companion: None,
            cycle_enemy: false,
            ability: false,
            slot: None,
            talent: None,
        }
    }
}

impl Input {
    fn valid(self) -> bool {
        self.x.abs() <= 1.
            && self.y.abs() <= 1.
            && self.yaw.abs() <= 1000.
            && (3.0..=14.0).contains(&self.zoom)
            && self.companion.is_none_or(|s| !self.next && (1..=4).contains(&s))
            && self.slot.is_none_or(|s| self.ability && (1..=10).contains(&s))
            && self
                .talent
                .is_none_or(|id| self.ability && self.slot.is_none() && (1..=MAX_TALENT_ID).contains(&id))
    }
    /// Rotate the local stick to the game's right-handed horizontal XY plane.
    pub fn direction(self) -> [f32; 2] {
        let length = self.x.hypot(self.y).max(1.);
        let (sin, cos) = self.yaw.sin_cos();
        [
            (cos * self.y + sin * self.x) / length,
            (sin * self.y - cos * self.x) / length,
        ]
    }
}

const STALE: Duration = Duration::from_millis(450);

/// Taps survive a render tick between two network ticks, but not a load, a disconnect or a stall.
#[derive(Default)]
struct Controls {
    axes: Option<(Input, Instant)>,
    switch: Option<(Instant, Option<u8>)>,
    cycle_enemy: Option<Instant>,
    attack: Option<Instant>,
    ability: Option<(Instant, Option<u8>, Option<i32>)>,
}

impl Controls {
    fn accept(&mut self, input: Input, now: Instant) {
        self.axes = Some((input, now));
        if input.next || input.companion.is_some() {
            self.switch = Some((now, input.companion));
        }
        if input.cycle_enemy {
            self.cycle_enemy = Some(now);
        }
        if input.attack {
            self.attack = Some(now);
        }
        if input.ability {
            self.ability = Some((now, input.slot, input.talent));
        }
    }
    fn poll(&mut self, now: Instant) -> Input {
        let fresh = |at: Instant| now.saturating_duration_since(at) < STALE;
        let mut input = self.axes.filter(|(_, t)| fresh(*t)).map(|(i, _)| i).unwrap_or_default();
        let switch = self.switch.take().filter(|(at, _)| fresh(*at));
        input.next = matches!(switch, Some((_, None)));
        input.companion = switch.and_then(|(_, slot)| slot);
        input.cycle_enemy = self.cycle_enemy.take().is_some_and(fresh);
        input.attack = self.attack.take().is_some_and(fresh);
        let ability = self.ability.take().filter(|(at, ..)| fresh(*at));
        input.ability = ability.is_some();
        input.slot = ability.and_then(|(_, slot, _)| slot);
        input.talent = ability.and_then(|(_, _, talent)| talent);
        input
    }
}

#[cfg(test)]
mod tests;
