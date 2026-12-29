//! Native co-op wire state. The recipient maps these records to actors already in its loaded save.
//! No character creation, script commands, asset paths or bone data cross the connection.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    /// Persistent start event. World deltas carry the playhead, not repeated start commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<Scene>,
    /// An NPC conversation is a presentation-only frame, without a playable world.
    pub dialogue: Option<DialogueView>,
    pub area: u32,
    pub area_tag: String,
    /// Host ID, resolved to a local active companion by the guest.
    pub actor: Option<u32>,
    /// Controlled party members by host ID, primary actor first. Empty means the actor alone.
    pub selection: Vec<u32>,
    /// Click-to-move destinations for the selected guest group, in host coordinates.
    pub destinations: Vec<(u32, [f32; 3])>,
    /// Most recent equipment request and its authoritative outcome.
    pub equipment: Option<(u32, super::EquipmentResult)>,
    /// Host-issued targeting generation and the ability to aim on the guest's own cursor.
    pub aim: Option<(u32, i32)>,
    /// Active timers for this actor only, keyed by ability and item tag. Both times are in seconds.
    pub cooldowns: Vec<(i32, String, f32, f32)>,
    /// Active sustained abilities on this actor.
    pub modes: Vec<i32>,
    pub paused: bool,
    /// Only tactical pause permits orders while the simulation is stopped.
    pub tactical_pause: bool,
    pub message: String,
    pub world_ms: i64,
    pub units: Vec<Unit>,
    pub props: Vec<Prop>,
}

/// A ShowLine or PlayCutscene event. The serial changes on a second visit to the
/// same line, but never when a vote or the available answers change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub serial: u64,
    /// Local resource key without extension. Only the installed index may resolve it.
    pub file: String,
    /// None denotes a standalone cut, Some denotes a line in a conversation.
    pub line: Option<u32>,
    pub speaker: Option<u32>,
    pub owner: Option<u32>,
    pub other: Option<u32>,
    pub partner: Option<u32>,
    pub slideshow: bool,
    pub cut: Option<SceneCut>,
    /// Stable identities for a guest that has not received a playable world yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identities: Vec<SceneIdentity>,
}

/// Only matching information, never a request to create a missing actor.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneIdentity {
    pub id: u32,
    pub tag: String,
    pub template: String,
    pub hero: bool,
    pub party: bool,
    pub placeable: bool,
}

/// The host resolves the cast and stage once. The native player evaluates all tracks locally.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneCut {
    pub at: [f32; 3],
    pub turn: [f32; 4],
    pub offset: [f32; 3],
    pub staged: bool,
    pub cast: Vec<(u16, u32)>,
}

impl Scene {
    pub fn referenced_objects(&self) -> impl Iterator<Item = u32> + '_ {
        [self.owner, self.other, self.speaker, self.partner]
            .into_iter()
            .flatten()
            .chain(self.cut.iter().flat_map(|cut| cut.cast.iter().map(|&(_, id)| id)))
    }

    fn valid_identities(&self) -> bool {
        if self.identities.len() > 256 + 4 || self.identities.windows(2).any(|p| p[0].id >= p[1].id) {
            return false;
        }
        let referenced: HashSet<_> = self.referenced_objects().collect();
        self.identities.iter().filter(|o| o.hero).count() <= 1
            && self.identities.iter().all(|o| {
                referenced.contains(&o.id)
                    && label(&o.tag, 192)
                    && label(&o.template, 192)
                    && (!o.hero || o.party)
                    && (!o.placeable || !o.party)
            })
    }

    pub fn valid(&self) -> bool {
        self.serial != 0
            && !self.file.is_empty()
            && self.file.len() <= 128
            && self
                .file
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            && [self.owner, self.other, self.speaker, self.partner]
                .into_iter()
                .flatten()
                .all(super::object_id)
            && (self.line.is_some() || self.cut.is_some())
            && self.line.is_none_or(|line| line < 1_000_000)
            && (!self.slideshow || (self.line.is_some() && self.cut.is_none()))
            && self.cut.as_ref().is_none_or(|cut| {
                cut.cast.len() <= 256
                    && cut.cast.iter().all(|&(_, id)| super::object_id(id))
                    && cut.cast.windows(2).all(|ab| ab[0].0 < ab[1].0)
                    && cut.at.iter().chain(&cut.offset).all(|v| v.abs() <= 1_000_000.)
                    && (0.99..=1.01).contains(&cut.turn.iter().map(|n| n * n).sum::<f32>())
            })
            && self.valid_identities()
    }
}

/// Only the host evaluates the visible reply order, conditions and action scripts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialogueView {
    pub generation: u32,
    pub guest_turn: bool,
    /// Display numbers only. The server decides ownership by connection ID.
    pub speaker: u8,
    pub viewer: u8,
    /// One non-binding suggestion per player, indexed by player number minus one.
    pub votes: [Option<u8>; 4],
    pub line: String,
    pub replies: Vec<String>,
}

impl DialogueView {
    pub const MAX_REPLIES: u8 = 32;
    pub const MAX_TEXT: usize = 4096;

    fn valid(&self) -> bool {
        self.generation != 0
            && (1..=4).contains(&self.speaker)
            && (2..=4).contains(&self.viewer)
            && self.guest_turn == (self.viewer == self.speaker)
            && self
                .votes
                .iter()
                .enumerate()
                .all(|(i, vote)| vote.is_none_or(|n| i + 1 != usize::from(self.speaker) && self.visible(n)))
            && label(&self.line, Self::MAX_TEXT)
            && self.replies.len() <= usize::from(Self::MAX_REPLIES)
            && self.replies.iter().all(|text| label(text, Self::MAX_TEXT))
    }

    pub fn visible(&self, choice: u8) -> bool {
        choice
            .checked_sub(1)
            .and_then(|i| self.replies.get(usize::from(i)))
            .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn accepts(&self, (generation, choice): (u32, u8)) -> bool {
        self.generation == generation && ((self.guest_turn && choice == 0) || self.visible(choice))
    }
}

/// A door or placeable to match against existing objects in the guest area.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prop {
    pub id: u32,
    pub tag: String,
    pub template: String,
    pub position: [f32; 3],
    pub door: bool,
    pub state: i32,
}

impl Prop {
    pub fn valid(&self) -> bool {
        super::object_id(self.id)
            && (0..=65535).contains(&self.state)
            && label(&self.tag, 192)
            && label(&self.template, 192)
            && self.position.iter().all(|n| n.abs() <= 1_000_000.0)
    }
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
    /// The host is playing a start, stop or standing turn from its movement tree.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transition: bool,
    /// Native locomotion graph, independent of the local asset's node IDs.
    /// Anchor slot and combat bit, four group weights, then eleven leaf weights.
    /// A leaf of 255 is inactive. Other leaf weights are in 0..=254.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion_mix: Option<[u8; 16]>,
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
            && (!self.transition || (!self.dead && self.action > 1))
            && self.motion_mix.is_none_or(|mix| {
                self.moving
                    && !self.transition
                    && !self.dead
                    && matches!(self.action, 56 | 70)
                    && mix[0] <= 21
                    && mix[5 + usize::from(mix[0] >> 1)] != 255
            })
            && self.speed.abs() <= 32.0
            && (!self.hero || self.party)
    }
}

impl Snapshot {
    pub const MAX_UNITS: usize = 128;
    pub const MAX_PROPS: usize = 128;
    pub const MAX_COOLDOWNS: usize = 128;
    pub const MAX_MODES: usize = 64;

    pub fn accepts_input(&self) -> bool {
        self.actor.is_some() && (!self.paused || self.tactical_pause)
    }

    /// Controlled host IDs, including the primary for a single-actor capture.
    pub fn selected(&self) -> &[u32] {
        if self.selection.is_empty() {
            self.actor.as_slice()
        } else {
            &self.selection
        }
    }

    pub fn valid_cooldown(ability: i32, tag: &str, left: f32, duration: f32) -> bool {
        (1..=super::MAX_TALENT_ID).contains(&ability)
            && label(tag, 192)
            && 0.0 < left
            && left <= duration
            && duration <= 86_400.0
    }

    fn valid_abilities(&self) -> bool {
        if !self.actor.is_some_and(super::object_id) {
            return self.aim.is_none() && self.cooldowns.is_empty() && self.modes.is_empty();
        }
        let abilities = 1..=super::MAX_TALENT_ID;
        if self
            .aim
            .is_some_and(|(generation, id)| generation == 0 || !abilities.contains(&id))
            || self.cooldowns.len() > Self::MAX_COOLDOWNS
            || self.modes.len() > Self::MAX_MODES
        {
            return false;
        }
        let mut modes = HashSet::with_capacity(self.modes.len());
        let mut timers = HashSet::with_capacity(self.cooldowns.len());
        self.modes.iter().all(|&id| abilities.contains(&id) && modes.insert(id))
            && self.cooldowns.iter().all(|(id, tag, left, duration)| {
                Self::valid_cooldown(*id, tag, *left, *duration) && timers.insert((*id, tag.to_ascii_lowercase()))
            })
    }

    /// A disconnected or loading host may send an empty snapshot without a controlled actor.
    pub fn valid(&self) -> bool {
        if self.scene.as_ref().is_some_and(|scene| {
            !scene.valid()
                || self.actor.is_some()
                || !self.units.is_empty()
                || !self.props.is_empty()
                || !(0..=86_400_000).contains(&self.world_ms)
        }) || self.dialogue.as_ref().is_some_and(|view| {
            !view.valid() || self.actor.is_some() || !self.units.is_empty() || !self.props.is_empty()
        }) || self.units.len() > Self::MAX_UNITS
            || self.equipment.is_some_and(|(seq, result)| {
                seq == 0
                    || (result.done && result.flash_full)
                    || result
                        .sound_row
                        .is_some_and(|row| !matches!(row, 0x0e | 0x11 | 0x13..=0x1c | 0x4e | 0x4f))
            })
            || self.props.len() > Self::MAX_PROPS
            || !label(&self.area_tag, 192)
            || !label(&self.message, 512)
        {
            return false;
        }
        if self.tactical_pause && (!self.paused || !self.actor.is_some_and(super::object_id)) {
            return false;
        }
        if !self.valid_abilities() {
            return false;
        }
        let selected = self.selected();
        if selected.len() > 4 || selected.first().copied() != self.actor {
            return false;
        }
        if self.destinations.len() > selected.len()
            || self.destinations.iter().enumerate().any(|(i, (id, point))| {
                !selected.contains(id)
                    || self.destinations[..i].iter().any(|(other, _)| other == id)
                    || !point.iter().all(|n| n.abs() <= 1_000_000.0)
            })
        {
            return false;
        }
        let mut ids = HashSet::with_capacity(self.units.len() + self.props.len());
        let mut hero = false;
        let mut assigned = 0;
        for unit in &self.units {
            if !unit.valid() || !ids.insert(unit.id) || unit.hero && hero {
                return false;
            }
            hero |= unit.hero;
            if selected.contains(&unit.id) {
                if !super::object_id(unit.id) || !unit.party || unit.dead || unit.hp < 1.0 {
                    return false;
                }
                assigned += 1;
            }
        }
        // Unit IDs are unique, so repeated or missing selections cannot reach the count.
        assigned == selected.len() && self.props.iter().all(|prop| prop.valid() && ids.insert(prop.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_identities_are_bounded_unique_and_only_for_referenced_objects() {
        let mut scene = Scene {
            serial: 1,
            file: "meeting".into(),
            line: Some(0),
            speaker: Some(3),
            owner: Some(3),
            partner: Some(4),
            identities: vec![
                SceneIdentity {
                    id: 3,
                    tag: "merchant".into(),
                    ..Default::default()
                },
                SceneIdentity {
                    id: 4,
                    hero: true,
                    party: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!(scene.valid());
        let encoded = serde_json::to_vec(&scene).unwrap();
        assert_eq!(serde_json::from_slice::<Scene>(&encoded).unwrap(), scene);
        for id in [3, 5] {
            scene.identities[1].id = id;
            assert!(!scene.valid());
        }
        scene.identities[1].id = 4;
        scene.identities[0].placeable = true;
        assert!(scene.valid());
        scene.identities[0].party = true;
        assert!(!scene.valid());
        scene.identities[0].party = false;
        scene.identities[0].tag = "x".repeat(193);
        assert!(!scene.valid());
        scene.identities[0].tag = "x\ny".into();
        assert!(!scene.valid());
    }

    #[test]
    fn destinations_are_finite_and_unique_per_selected_member() {
        let mut frame = Snapshot {
            actor: Some(1),
            selection: vec![1, 2],
            units: (1..=3)
                .map(|id| Unit {
                    id,
                    hp: 10.,
                    party: true,
                    ..Default::default()
                })
                .collect(),
            destinations: vec![(1, [1.; 3]), (2, [2.; 3])],
            ..Default::default()
        };
        assert!(frame.valid());
        for invalid in [(1, [0.; 3]), (3, [0.; 3]), (2, [f32::NAN; 3]), (2, [1_000_001.; 3])] {
            frame.destinations[1] = invalid;
            assert!(!frame.valid());
        }
    }

    #[test]
    fn only_a_living_party_member_can_hold_the_guest_seat() {
        let mut frame = Snapshot::default();
        assert!(frame.valid());
        assert!(frame.selected().is_empty());
        frame.actor = Some(7);
        assert!(!frame.valid());
        frame.units.push(Unit {
            id: 7,
            hp: 8.0,
            party: true,
            ..Default::default()
        });
        assert!(frame.valid());
        assert_eq!(frame.selected(), &[7]);
        frame.units[0].hero = true;
        assert!(frame.valid());
        frame.units[0].hero = false;
        frame.units[0].dead = true;
        assert!(!frame.valid());
        frame.units[0].dead = false;
        frame.units[0].party = false;
        assert!(!frame.valid());
    }

    #[test]
    fn group_selection_requires_distinct_living_party_members_and_primary_first() {
        let mut frame = Snapshot {
            actor: Some(3),
            units: (1..=5)
                .map(|id| Unit {
                    id,
                    hp: 10.,
                    party: true,
                    ..Unit::default()
                })
                .collect(),
            ..Snapshot::default()
        };
        for selection in [vec![], vec![3], vec![3, 1, 4, 2]] {
            frame.selection = selection;
            assert!(frame.valid());
        }
        for selection in [vec![1, 3], vec![1], vec![3, 3], vec![3, 8], vec![3, 1, 4, 2, 5]] {
            frame.selection = selection;
            assert!(!frame.valid());
        }
        frame.selection = vec![3, 1];
        frame.actor = None;
        assert!(!frame.valid());
        frame.actor = Some(3);
        frame.units[0].party = false;
        assert!(!frame.valid());
        frame.units[0].party = true;
        frame.units[0].dead = true;
        assert!(!frame.valid());
        frame.units[0].dead = false;
        frame.units[0].hp = 0.;
        assert!(!frame.valid());
        frame.units[0].hp = 10.;
        for invalid in [0, u32::MAX] {
            frame.units[0].id = invalid;
            frame.selection[1] = invalid;
            assert!(!frame.valid());
        }
    }

    #[test]
    fn props_are_bounded_and_unambiguous_with_units() {
        let mut frame = Snapshot::default();
        let prop = |id| Prop {
            id,
            ..Default::default()
        };
        frame.props = (1..=Snapshot::MAX_PROPS as u32).map(prop).collect();
        assert!(frame.valid());
        frame.props.push(prop(999));
        assert!(!frame.valid());
        frame.props.pop();
        frame.props[0].id = 2;
        assert!(!frame.valid());
        frame.props[0] = prop(1);
        frame.units.push(Unit {
            id: 1,
            ..Unit::default()
        });
        assert!(!frame.valid());
        for invalid in [
            prop(0),
            prop(u32::MAX),
            Prop { state: -1, ..prop(1) },
            Prop {
                state: 65536,
                ..prop(1)
            },
            Prop {
                position: [f32::NAN; 3],
                ..prop(1)
            },
            Prop {
                template: "x".repeat(193),
                ..prop(1)
            },
        ] {
            assert!(!invalid.valid());
        }
    }

    #[test]
    fn only_a_tactical_pause_keeps_orders_enabled_while_paused() {
        let mut frame = Snapshot {
            paused: true,
            tactical_pause: true,
            units: vec![Unit {
                id: 8,
                hp: 10.,
                party: true,
                ..Unit::default()
            }],
            ..Snapshot::default()
        };
        assert!(!frame.valid() && !frame.accepts_input());
        frame.actor = Some(8);
        assert!(frame.valid() && frame.accepts_input());
        frame.paused = false;
        assert!(!frame.valid());
        frame.tactical_pause = false;
        assert!(frame.valid() && frame.accepts_input());
        frame.paused = true;
        assert!(frame.valid() && !frame.accepts_input());
    }

    #[test]
    fn only_a_valid_companion_can_receive_a_bounded_aim() {
        let mut frame = Snapshot {
            aim: Some((1, 200_123)),
            units: vec![Unit {
                id: 8,
                hp: 10.,
                party: true,
                ..Unit::default()
            }],
            ..Snapshot::default()
        };
        assert!(!frame.valid());
        frame.actor = Some(8);
        assert!(frame.valid());
        for bad in [(0, 1), (1, 0), (1, -1), (1, crate::MAX_TALENT_ID + 1)] {
            frame.aim = Some(bad);
            assert!(!frame.valid());
        }
    }

    #[test]
    fn replicated_cooldowns_and_modes_are_bounded_and_unique_per_actor() {
        let mut frame = Snapshot {
            cooldowns: vec![(3, "staff".into(), 1., 4.), (3, "tome".into(), 2., 2.)],
            modes: vec![4, 5],
            ..Snapshot::default()
        };
        assert!(!frame.valid_abilities());
        frame.actor = Some(7);
        assert!(frame.valid_abilities());
        frame.cooldowns.push((3, "Staff".into(), 3., 9.));
        assert!(!frame.valid_abilities());
        frame.cooldowns.pop();
        for id in [0, -1, 4, crate::MAX_TALENT_ID + 1] {
            frame.modes.push(id);
            assert!(!frame.valid_abilities());
            frame.modes.pop();
        }
        frame.modes = (1..=Snapshot::MAX_MODES as i32 + 1).collect();
        assert!(!frame.valid_abilities());
        frame.modes.clear();
        frame.cooldowns = (1..=Snapshot::MAX_COOLDOWNS as i32 + 1)
            .map(|id| (id, String::new(), 1., 1.))
            .collect();
        assert!(!frame.valid_abilities());
        frame.cooldowns.pop();
        assert!(frame.valid_abilities());
        for (id, tag, left, duration) in [
            (0, "", 1., 1.),
            (1, "bad\n", 1., 1.),
            (1, "", 0., 1.),
            (1, "", 2., 1.),
            (1, "", f32::NAN, 1.),
            (1, "", 1., f32::INFINITY),
            (1, "", 1., 86_401.),
        ] {
            assert!(!Snapshot::valid_cooldown(id, tag, left, duration));
        }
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
