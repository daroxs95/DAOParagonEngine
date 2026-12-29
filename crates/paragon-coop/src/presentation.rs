//! Presentation orders select rows in the local install or raise native notices.
//! They carry no scripts, file paths or serialized gameplay effects.
use serde::{Deserialize, Serialize};

use super::object_id;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PresentationEvent {
    Approval {
        follower: u32,
        amount: i32,
    },
    ItemsReceived,
    LevelUp {
        creature: u32,
        set: bool,
    },
    Money {
        amount: i32,
    },
    QuestNotice {
        resref: String,
        name: String,
        completed: bool,
    },
    QuestBanner {
        resref: String,
        name: String,
        priority: i32,
    },
    Trails {
        creature: u32,
        on: bool,
    },
    Place {
        object: u32,
        row: i32,
    },
    Show {
        object: u32,
        id: i32,
        row: i32,
    },
    Stop {
        object: u32,
        id: i32,
        immediate: bool,
    },
    /// A one-shot belongs to an object or to a point and yaw in the current area.
    PlayOnce {
        object: Option<u32>,
        id: i32,
        row: i32,
        at: Option<([f32; 3], f32)>,
        scale: f32,
        tint: Option<[f32; 3]>,
    },
    Overlay {
        object: u32,
        row: i32,
        force: bool,
    },
    /// A native body action. The generation is the host's wrapping PlayingRows counter.
    Played {
        object: u32,
        row: i32,
        plays: u32,
        speed: f32,
        blend: f32,
        restart: bool,
    },
    Floaty {
        object: u32,
        text: String,
        style: i32,
        colour: u32,
        duration: f32,
    },
    Damage {
        damager: u32,
        target: u32,
    },
}

impl PresentationEvent {
    /// Only brief world effects expire behind a menu, scene or connection stall.
    /// Keep party notifications and both edges of an effect's lifetime in order.
    pub fn transient(&self) -> bool {
        matches!(
            self,
            Self::Place { .. }
                | Self::PlayOnce { .. }
                | Self::Overlay { .. }
                | Self::Played { .. }
                | Self::Floaty { .. }
                | Self::Damage { .. }
        )
    }

    /// Keep cosmetic orders bounded and separate local marker IDs (negative)
    /// from effect IDs assigned by the rules.
    pub fn valid(&self) -> bool {
        let table_row = |row| (1..=999_999).contains(&row);
        match *self {
            Self::Approval { follower, amount } => object_id(follower) && (-200..=200).contains(&amount),
            Self::ItemsReceived => true,
            Self::LevelUp { creature, .. } | Self::Trails { creature, .. } => object_id(creature),
            Self::Money { amount } => amount != 0 && amount != i32::MIN,
            Self::QuestNotice {
                ref resref, ref name, ..
            }
            | Self::QuestBanner {
                ref resref, ref name, ..
            } => {
                !resref.is_empty()
                    && resref.len() <= 128
                    && resref
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                    && name.len() <= 256
                    && !name.contains(['<', '>'])
                    && !name.chars().any(char::is_control)
            }
            Self::Place { object, row } | Self::Overlay { object, row, .. } => object_id(object) && table_row(row),
            Self::Played {
                object,
                row,
                speed,
                blend,
                ..
            } => {
                // Row zero belongs to the movement graph. Positive blend rates are inverted
                // to make a Duration, so even finite values close to zero must be bounded.
                object_id(object)
                    && (1..=65535).contains(&row)
                    && speed.abs() <= 32.0
                    && (blend == -1.0 || blend == 0.0 || (0.001..=100_000.0).contains(&blend))
            }
            Self::Show { object, id, row } => object_id(object) && id >= 0 && table_row(row),
            Self::Stop { object, id, .. } => object_id(object) && id >= 0,
            Self::PlayOnce {
                object,
                id,
                row,
                at,
                scale,
                tint,
            } => {
                let placed = match (object, at) {
                    (Some(id), None) => object_id(id),
                    (None, Some((point, yaw))) => point.iter().all(|n| n.abs() <= 1_000_000.0) && yaw.abs() <= 360.0,
                    _ => false,
                };
                placed
                    && id >= 0
                    && table_row(row)
                    && scale > 0.0
                    && scale <= 256.0
                    && tint.is_none_or(|rgb| rgb.iter().all(|n| n.abs() <= 255.0))
            }
            Self::Floaty {
                object,
                ref text,
                style,
                duration,
                ..
            } => {
                object_id(object)
                    && (0..=2).contains(&style)
                    && (0.0..=30.0).contains(&duration)
                    && !text.is_empty()
                    && text.len() <= 160
                    && !text.contains(['<', '>'])
                    && !text.chars().any(char::is_control)
            }
            Self::Damage { damager, target } => object_id(damager) && object_id(target),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PresentationEvent::*;

    #[test]
    fn body_plays_round_trip_without_allowing_movement_rows_or_unsafe_rates() {
        let play = |object, row, speed, blend| Played {
            object,
            row,
            speed,
            blend,
            restart: false,
            plays: u32::MAX,
        };
        let event = play(1, 120, 1.25, -1.0);
        assert!(event.valid() && event.transient());
        let bytes = serde_json::to_vec(&event).unwrap();
        assert_eq!(
            serde_json::from_slice::<super::PresentationEvent>(&bytes).unwrap(),
            event
        );
        assert!(play(1, 1, 0., 0.).valid());
        assert!(!play(0, 120, 1., 8.).valid());
        assert!(!play(1, 0, 1., 8.).valid());
        assert!(!play(1, 65536, 1., 8.).valid());
        assert!(!play(1, 120, f32::NAN, 8.).valid());
        assert!(!play(1, 120, 1., f32::INFINITY).valid());
        assert!(!play(1, 120, 1., f32::MIN_POSITIVE).valid());
    }

    #[test]
    fn party_notices_survive_menu_frames_but_reject_invalid_references_and_markup() {
        let quest = |resref: &str, name: &str| QuestNotice {
            resref: resref.into(),
            name: name.into(),
            completed: true,
        };
        let notice = quest("gen_quest_02", "Une quête");
        assert!(notice.valid() && !notice.transient());
        assert!(!quest("../plot", "quest").valid());
        assert!(!quest("plot", "<img>").valid());
        assert!(!quest("plot", &"é".repeat(129)).valid());
        assert!(!Approval { follower: 0, amount: 5 }.valid());
        assert!(!Money { amount: i32::MIN }.valid());
        assert!(!Trails { creature: 1, on: false }.transient());
        assert!(Damage { damager: 1, target: 2 }.transient());
    }

    #[test]
    fn only_short_plain_text_is_visible_on_the_wire() {
        let hit = |text: String| Floaty {
            object: u32::MAX - 1,
            text,
            style: 2,
            colour: u32::MAX,
            duration: 23.456_789,
        };
        let event = hit("\\".repeat(160));
        assert!(event.valid());
        let bytes = serde_json::to_vec(&event).unwrap();
        assert!(bytes.len() <= 512);
        assert_eq!(
            serde_json::from_slice::<super::PresentationEvent>(&bytes).unwrap(),
            event
        );
        for text in ["", "a\0b", "<img src='item'>", &"é".repeat(81)] {
            assert!(!hit(text.into()).valid());
        }
    }

    #[test]
    fn invalid_targets_and_nonfinite_visual_parameters_are_rejected() {
        let instant = |object, at, scale, tint| PlayOnce {
            object,
            id: 1,
            row: 25,
            at,
            scale,
            tint,
        };
        let at = Some(([1.0, 0.0, 0.0], 60.0));
        assert!(instant(None, at, 1.0, None).valid());
        assert!(!instant(Some(2), at, 1.0, None).valid());
        assert!(!instant(None, None, 1.0, None).valid());
        assert!(!instant(None, at, f32::NAN, None).valid());
        assert!(!instant(Some(1), None, 1.0, Some([f32::INFINITY; 3])).valid());
        assert!(!Place { object: 0, row: 12 }.valid());
        assert!(
            !Show {
                object: 12,
                id: -1,
                row: 12
            }
            .valid()
        );
    }
}
