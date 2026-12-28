//! Native co-op wire state. The recipient maps these records to actors already in its loaded save.
//! No character creation, script commands, asset paths or bone data cross the connection.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub area: u32,
    pub area_tag: String,
    /// Host ID, resolved to a local active companion by the guest.
    pub actor: Option<u32>,
    pub paused: bool,
    pub message: String,
    pub world_ms: i64,
    pub units: Vec<Unit>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub id: u32,
    pub tag: String,
    /// Compared with local template names, never used to open a file.
    pub template: String,
    pub hero: bool,
    pub party: bool,
    pub position: [f32; 3],
    /// In degrees, using the game's right-handed coordinate system.
    pub facing: f32,
    pub hp: f32,
    pub stamina: f32,
    pub dead: bool,
    pub target: Option<u32>,
    pub fighting: bool,
    pub armed: [bool; 2],
    pub moving: bool,
    /// A local animation table row, never a gameplay command.
    pub action: i32,
    pub plays: u32,
    pub speed: f32,
}

fn label(value: &str, max: usize) -> bool {
    value.len() <= max && !value.chars().any(char::is_control)
}

impl Unit {
    pub fn valid(&self) -> bool {
        label(&self.tag, 192)
            && label(&self.template, 192)
            && self.position.iter().all(|n| n.abs() <= 1_000_000.0)
            && self.facing.abs() <= 181.0
            && self.hp.abs() <= 10_000_000.0
            && self.stamina.abs() <= 10_000_000.0
            && (0..=65535).contains(&self.action)
            && self.speed.abs() <= 32.0
            && (!self.hero || self.party)
    }
}

impl Snapshot {
    pub const MAX_UNITS: usize = 128;

    /// A disconnected or loading host may send an empty snapshot without a controlled actor.
    pub fn valid(&self) -> bool {
        if self.units.len() > Self::MAX_UNITS || !label(&self.area_tag, 192) || !label(&self.message, 512) {
            return false;
        }
        let mut ids = HashSet::with_capacity(self.units.len());
        let mut hero = false;
        let mut assigned = self.actor.is_none();
        for unit in &self.units {
            if !unit.valid() || !ids.insert(unit.id) || unit.hero && hero {
                return false;
            }
            hero |= unit.hero;
            if self.actor == Some(unit.id) {
                assigned = unit.party && !unit.hero && !unit.dead && unit.hp >= 1.0;
            }
        }
        assigned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_living_companion_can_hold_the_guest_seat() {
        let mut frame = Snapshot::default();
        assert!(frame.valid());
        frame.actor = Some(7);
        assert!(!frame.valid());
        frame.units.push(Unit {
            id: 7,
            hp: 8.0,
            party: true,
            ..Default::default()
        });
        assert!(frame.valid());
        frame.units[0].hero = true;
        assert!(!frame.valid());
        frame.units[0].hero = false;
        frame.units[0].dead = true;
        assert!(!frame.valid());
        frame.units[0].dead = false;
        frame.units[0].party = false;
        assert!(!frame.valid());
    }

    #[test]
    fn reject_invalid_bounds_ambiguous_units_and_extra_commands() {
        let mut frame = Snapshot::default();
        frame.units.push(Unit::default());
        let json = serde_json::to_string(&frame).unwrap();
        assert_eq!(frame, serde_json::from_str(&json).unwrap());
        assert!(serde_json::from_str::<Snapshot>(&json.replacen('{', r#"{"command":"load","#, 1)).is_err());
        frame.units[0].position[0] = f32::NAN;
        assert!(!frame.valid());
        frame.units[0].position[0] = 0.0;
        frame.units.push(Unit::default());
        assert!(!frame.valid());
        frame.units = (0..=Snapshot::MAX_UNITS)
            .map(|id| Unit {
                id: id as u32,
                ..Default::default()
            })
            .collect();
        assert!(!frame.valid());
        frame.units.pop();
        assert!(frame.valid());
        frame.message = "x".repeat(513);
        assert!(!frame.valid());
    }
}
