//! Native co-op. The host shares a campaign checkpoint and bounded state updates
//! with up to three guests. Guests send controls and frame acknowledgements.

mod delta;
pub mod launch;
mod presentation;
pub use presentation::PresentationEvent;
mod snapshot;
mod transport;

pub use snapshot::{DialogueView, Prop, Scene, SceneCut, SceneIdentity, Snapshot, Unit};
pub use transport::{Client, GuestUpdate, Host, LobbyReservation};

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

/// One host plus the three other slots on the party bar.
pub const MAX_GUESTS: usize = 3;
pub const PORT: u16 = 39772;
pub const SAVE_NAME: &str = "Companion/Slot_1";
pub const SAVE_PATH: &str = "Characters/Companion/Saves/Slot_1/savegame.das";
/// Includes the six-digit DLC talent IDs. The host also checks the companion's learned list.
pub const MAX_TALENT_ID: i32 = 999_999;
/// Matches paragon_core::gui::quickbar::QUICKSLOTS. Mouse clicks reach the whole bar.
pub const QUICKSLOTS: u8 = 50;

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

/// A click on a host-issued aim. The host still checks the companion, target and location.
#[derive(Debug, Copy, Clone, PartialEq, Deserialize, Serialize)]
pub enum AimPick {
    Object(u32),
    Point([f32; 3]),
    Cancel,
}

fn object_id(id: u32) -> bool {
    id != 0 && id != u32::MAX
}

impl AimPick {
    fn valid(self) -> bool {
        match self {
            Self::Object(id) => object_id(id),
            Self::Point(point) => point.iter().all(|n| n.abs() <= 1_000_000.0),
            Self::Cancel => true,
        }
    }
}

/// Character operations on the assigned actor. Item references include a marker
/// to reject stale IDs after changing saves or equipment. The host checks ownership.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub enum GearAction {
    Equip {
        item: u32,
        marker: u64,
        slot: u8,
    },
    Unequip {
        item: u32,
        marker: u64,
    },
    SwapWeapons,
    AutoLevelUp,
    SetAutoLevel {
        enabled: bool,
    },
    LevelUp {
        attributes: [u8; 6],
        abilities: [i32; 16],
        specialization: i32,
    },
    /// Unlike numbered shortcuts, quickbar edits use the game's zero-based slots.
    Quickslot {
        slot: u8,
        ability: i32,
        item: Option<(u32, u64)>,
    },
}

impl GearAction {
    fn valid(self) -> bool {
        let valid_item = |(item, marker)| object_id(item) && marker != 0;
        match self {
            Self::Equip { item, marker, slot } => valid_item((item, marker)) && (slot < 20 || slot == u8::MAX),
            Self::Unequip { item, marker } => valid_item((item, marker)),
            Self::SwapWeapons | Self::AutoLevelUp | Self::SetAutoLevel { .. } => true,
            Self::LevelUp {
                attributes,
                abilities,
                specialization,
            } => {
                attributes.iter().all(|&n| n <= 100)
                    && abilities
                        .iter()
                        .chain([&specialization])
                        .all(|id| (0..=MAX_TALENT_ID).contains(id))
            }
            Self::Quickslot { slot, ability, item } => {
                slot < QUICKSLOTS
                    && (0..=MAX_TALENT_ID).contains(&ability)
                    && item.is_none_or(|reference| ability != 0 && valid_item(reference))
            }
        }
    }
}

/// The outcome of the host's native inventory operation. A full pack may
/// still accept a stack, so only the engine that tried the move can decide.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EquipmentResult {
    pub done: bool,
    pub sound_row: Option<u8>,
    pub flash_full: bool,
}

#[derive(Debug, Copy, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// Correlates a guest equipment request with its result, independently
    /// of the connection's packet sequence. Zero for untracked controls.
    pub seq: u32,
    pub x: f32,
    pub y: f32,
    pub yaw: f32,
    pub zoom: f32,
    /// Desired tactical pause state on a Space press. Never a repeated toggle.
    pub pause: Option<bool>,
    pub attack: bool,
    /// Host ID under the cursor for a direct attack.
    pub attack_target: Option<u32>,
    /// Host ID of the clicked world object.
    pub interact: Option<u32>,
    /// Host offer generation and one-based reply or suggestion. Only the speaker can skip (zero).
    pub reply: Option<(u32, u8)>,
    /// One right-click on the ground, interpreted as a destination by the host.
    pub walk: Option<[f32; 3]>,
    pub gear: Option<GearAction>,
    pub next: bool,
    /// One-based party-bar slot (F1 to F4), never an object ID.
    pub companion: Option<u8>,
    /// Party-bar selection. Bit zero denotes slot 1 and bit three denotes slot 4.
    pub selection: Option<u8>,
    /// Shift toggles a single companion or adds the dragged slots to the current group.
    pub inclusive: bool,
    /// One press of the native select-all toggle, resolved against the host's current party.
    pub toggle_all: bool,
    pub cycle_enemy: bool,
    /// Expected host companion at input time. Never authorizes taking a seat.
    pub caster: Option<u32>,
    pub ability: bool,
    pub force_self: bool,
    pub slot: Option<u8>,
    /// A spell or talent from the book.
    pub talent: Option<i32>,
    /// Echo the particular aim the host advertised so stale clicks cannot finish a later cast.
    pub pick: Option<(u32, AimPick)>,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            seq: 0,
            x: 0.,
            y: 0.,
            yaw: 0.,
            zoom: 7.,
            pause: None,
            attack: false,
            attack_target: None,
            interact: None,
            reply: None,
            walk: None,
            gear: None,
            next: false,
            companion: None,
            selection: None,
            inclusive: false,
            toggle_all: false,
            cycle_enemy: false,
            caster: None,
            ability: false,
            force_self: false,
            slot: None,
            talent: None,
            pick: None,
        }
    }
}

impl Input {
    pub fn changes_party(&self) -> bool {
        self.next || self.companion.is_some() || self.selection.is_some() || self.toggle_all
    }

    fn action_count(&self) -> usize {
        [
            self.ability,
            self.attack,
            self.pick.is_some(),
            self.interact.is_some(),
            self.reply.is_some(),
            self.walk.is_some(),
            self.gear.is_some(),
        ]
        .into_iter()
        .filter(|&active| active)
        .count()
    }

    fn valid(self) -> bool {
        let switches = [
            self.next,
            self.companion.is_some(),
            self.selection.is_some(),
            self.toggle_all,
        ];
        self.x.abs() <= 1.
            && self.y.abs() <= 1.
            && self.yaw.abs() <= 1000.
            && (3.0..=14.0).contains(&self.zoom)
            && switches.into_iter().filter(|&active| active).count() <= 1
            && self.companion.is_none_or(|s| (1..=4).contains(&s))
            && self.selection.is_none_or(|mask| (1..=0b1111).contains(&mask))
            && (!self.inclusive || self.companion.is_some() || self.selection.is_some())
            && self.caster.is_none_or(object_id)
            && self.attack_target.is_none_or(|id| self.attack && object_id(id))
            && self.action_count() <= 1
            && self.reply.is_none_or(|(generation, choice)| {
                generation != 0
                    && choice <= DialogueView::MAX_REPLIES
                    && !self.changes_party()
                    && self.pause.is_none()
                    && self.caster.is_none()
                    && !self.cycle_enemy
                    && self.x == 0.
                    && self.y == 0.
            })
            && self.interact.is_none_or(|id| self.caster.is_some() && object_id(id))
            && self
                .walk
                .is_none_or(|point| self.caster.is_some() && AimPick::Point(point).valid())
            && self.gear.is_none_or(|action| self.caster.is_some() && action.valid())
            && (!self.force_self || self.ability)
            && self
                .pick
                .is_none_or(|(generation, pick)| generation != 0 && pick.valid())
            && self.slot.is_none_or(|s| self.ability && (1..=QUICKSLOTS).contains(&s))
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
// At one command per 33 ms network tick, even a full queue fits within the freshness window.
const MAX_COMMANDS: usize = 8;

/// Keep the latest continuous controls and desired pause state, but deliver discrete
/// presses once and in order. Both ends discard the whole buffer on an epoch reset.
#[derive(Default)]
struct Controls {
    axes: Option<(Input, Instant)>,
    pause: Option<(Instant, bool, Option<u32>)>,
    commands: VecDeque<(Instant, Input)>,
}

impl Controls {
    fn retain_selection(&mut self) {
        self.commands.retain(|(_, order)| order.changes_party());
        self.axes = None;
        self.pause = None;
    }

    fn expire(&mut self, now: Instant) {
        while self
            .commands
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= STALE)
        {
            self.commands.pop_front();
        }
    }

    fn accept(&mut self, input: Input, now: Instant) {
        self.expire(now);
        if input.changes_party() {
            // The new selection depends on earlier changes, but invalidates orders
            // and movement sampled for the previous group.
            self.retain_selection();
        } else {
            self.axes = Some((input, now));
            if let Some(caster) = input.caster
                && (self.pause.is_some_and(|(_, _, id)| id != Some(caster))
                    || self
                        .commands
                        .iter()
                        .any(|(_, order)| order.caster.is_some_and(|id| id != caster)))
            {
                // An ownership change also invalidates unbound target cycles in
                // this batch. A neutral controls sample has no caster at all.
                self.commands.retain(|(_, order)| order.changes_party());
                self.pause = None;
            }
            if let Some(desired) = input.pause {
                self.pause = Some((now, desired, input.caster));
            }
            if input.action_count() == 0 && !input.cycle_enemy {
                return;
            }
            // A new conversation prompt supersedes queued orders from the world
            // or an earlier prompt. A neutral frame must not discard a reply.
            let prompt = input.reply.map(|r| r.0);
            if prompt.is_some() {
                self.pause = None;
            }
            if self
                .commands
                .back()
                .is_some_and(|(_, order)| order.reply.map(|r| r.0) != prompt)
            {
                self.commands.clear();
            }
        }
        if self.commands.len() < MAX_COMMANDS {
            self.commands.push_back((now, input));
        }
    }

    fn poll(&mut self, now: Instant) -> Input {
        let fresh = |at: Instant| now.saturating_duration_since(at) < STALE;
        self.expire(now);
        let pending = self.commands.pop_front().map(|(_, input)| input);
        if let Some(switch) = pending.filter(Input::changes_party) {
            return Input {
                next: switch.next,
                companion: switch.companion,
                selection: switch.selection,
                inclusive: switch.inclusive,
                toggle_all: switch.toggle_all,
                ..Input::default()
            };
        }
        let mut input = self.axes.filter(|(_, t)| fresh(*t)).map(|(i, _)| i).unwrap_or_default();
        let pause = self.pause.take().filter(|(at, ..)| fresh(*at));
        let action = pending.unwrap_or_default();
        input.cycle_enemy = action.cycle_enemy;
        // Replies survive neutral frames, never repeat with held movement and never
        // carry a queued pause, party change or action into the conversation.
        if action.reply.is_some() {
            return Input {
                reply: action.reply,
                ..Input::default()
            };
        }
        input.reply = None;
        input.caster = if action.action_count() != 0 {
            action.caster
        } else {
            pause.and_then(|(_, _, id)| id)
        };
        // Never relabel a pause request as belonging to a different character.
        input.pause = pause.and_then(|(_, state, id)| (id == input.caster).then_some(state));
        input.pick = action.pick;
        // Simultaneous local presses resolve to one action before serialization.
        input.gear = action.gear.filter(|_| input.pick.is_none());
        input.seq = if input.gear.is_some() { action.seq } else { 0 };
        input.ability = action.ability && input.pick.is_none() && input.gear.is_none();
        input.force_self = input.ability && action.force_self;
        input.slot = action.slot.filter(|_| input.ability);
        input.talent = action.talent.filter(|_| input.ability);
        let world_click = !input.ability && input.pick.is_none() && input.gear.is_none();
        input.interact = action.interact.filter(|_| world_click);
        input.attack = action.attack && world_click && input.interact.is_none();
        input.walk = action
            .walk
            .filter(|_| world_click && input.interact.is_none() && !input.attack);
        input.attack_target = action.attack_target.filter(|_| input.attack);
        input
    }
}

#[cfg(test)]
mod tests;
