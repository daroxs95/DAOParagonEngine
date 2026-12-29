//! Apply a resolved movement blend to the drawing. The movement controller or a
//! synchronized sample can supply it. Neither playback path moves the actor.

use super::{GroupClock, ensure_looping, is_releasing, stop_inactive_pause};
use crate::creature::anim::MovementTreeNodes;
use crate::creature::clipset::ClipSet;
use crate::scripting::performer::{MOVE_BLEND, Performer};
use bevy::prelude::*;
use paragon_core::ai::movement::anim_controller::MovementAnimController;
use paragon_core::animation::playing::PlayingRows;

/// Stable clip roles, independent of the order in which this model loaded its graph.
pub(super) fn slots(tree: &MovementTreeNodes) -> [Option<AnimationNodeIndex>; 11] {
    let [f, fl, fr, b, bl, br] = tree.strafe;
    [
        tree.walk_forward,
        tree.walk_backward,
        tree.run,
        tree.run_lean.map(|(l, _)| l),
        tree.run_lean.map(|(_, r)| r),
        f,
        fl,
        fr,
        b,
        bl,
        br,
    ]
}

pub(super) struct MotionGroup {
    pub(super) combat: bool,
    pub(super) anchor: AnimationNodeIndex,
    pub(super) rate: f32,
    pub(super) groups: (f32, f32, f32, f32),
    pub(super) leaves: Vec<(AnimationNodeIndex, f32)>,
}

impl MotionGroup {
    pub(super) fn cycle_anchor(tree: &MovementTreeNodes, running: bool, backward: bool) -> Option<AnimationNodeIndex> {
        if backward {
            tree.walk_backward.or(tree.walk_forward).or(tree.run)
        } else if running {
            tree.run.or(tree.walk_forward)
        } else {
            tree.walk_forward.or(tree.run)
        }
    }

    /// Keep a common clock across all leaves, including a change of anchor. Only the
    /// movement controller can consume a pending MvmtSetOffset from its own clip events.
    pub(super) fn show(
        self,
        performer: &Performer,
        pause: Option<AnimationNodeIndex>,
        player: &mut AnimationPlayer,
        rows: Option<&mut PlayingRows>,
        mut clips: Option<&mut ClipSet>,
        mut anim: Option<&mut MovementAnimController<AnimationNodeIndex>>,
    ) {
        let Some(graph) = &performer.movement else { return };
        let tree = graph.active(self.combat);
        let mut clock = GroupClock::for_tree(player, clips.as_deref(), tree);
        if let (Some(set), Some(rows)) = (clips.as_deref_mut(), rows) {
            set.activate_motion(self.combat, MOVE_BLEND);
            if set.main() != Some(self.anchor) || !player.is_playing_animation(self.anchor) {
                let (seek, _) = clock.resolve(anim.as_deref_mut());
                set.play_movement(rows, player, self.anchor, MOVE_BLEND)
                    .repeat()
                    .set_speed(self.rate)
                    .set_seek_time(seek);
            }
        }
        let mut active = Vec::with_capacity(self.leaves.len());
        for &(node, _) in &self.leaves {
            let seek = clock.seek_for(player, node, anim.as_deref_mut());
            if ensure_looping(player, node, self.rate, seek) {
                active.push(node);
            }
        }
        // A direction or stance change may leave clips from either tree running.
        let nodes = std::iter::once(&graph.exploring)
            .chain(&graph.combat)
            .flat_map(slots)
            .flatten();
        for node in nodes {
            if !active.contains(&node) && player.is_playing_animation(node) && !is_releasing(clips.as_deref(), node) {
                player.stop(node);
            }
        }
        stop_inactive_pause(Some(performer), pause, clips.as_deref(), player);
        if let Some(set) = clips {
            set.set_movement_group_state(self.groups, &self.leaves);
            set.set_movement_leaves(&active);
        }
    }
}

#[cfg(feature = "coop")]
mod sampled {
    use super::*;
    use crate::creature::anim::MovementGraph;
    use crate::movement::walk::start_stop::show_transition;

    /// Byte zero carries the anchor slot and stance. Groups take the full byte range.
    /// A leaf at zero weight is still playing in phase, so reserve 255 for absent leaves.
    pub(crate) fn capture_mix(performer: &Performer, clips: &ClipSet) -> Option<[u8; 16]> {
        let state = clips.movement_blend()?;
        if state.deactivating || state.motion_deactivating {
            return None;
        }
        let tree = performer.movement.as_ref()?.active(state.combat);
        let nodes = slots(tree);
        let main = clips.main()?;
        let anchor = nodes.iter().position(|&slot| slot == Some(main))?;
        let mut bytes = [u8::MAX; 16];
        bytes[0] = (anchor as u8) << 1 | u8::from(state.combat);
        let (walk, run, forward, backward) = state.group_weights;
        for (byte, weight) in bytes[1..5].iter_mut().zip([walk, run, forward, backward]) {
            *byte = (weight.clamp(0., 1.) * 255.).round() as u8;
        }
        for (byte, slot) in bytes[5..].iter_mut().zip(nodes) {
            if let Some(node) = slot
                && let Some(&(_, weight)) = state.leaf_weights.iter().find(|&&(n, _)| n == node)
            {
                *byte = (weight.clamp(0., 1.) * 254.).round() as u8;
            }
        }
        (bytes[5 + anchor] != u8::MAX).then_some(bytes)
    }

    impl MotionGroup {
        fn from_mix(graph: &MovementGraph, bytes: [u8; 16], rate: f32) -> Option<Self> {
            let combat = bytes[0] & 1 != 0;
            if combat && graph.combat.is_none() {
                return None;
            }
            let nodes = slots(graph.active(combat));
            let slot = usize::from(bytes[0] >> 1);
            let anchor = (*nodes.get(slot)?)?;
            if bytes[5 + slot] == u8::MAX {
                return None;
            }
            let mut leaves = Vec::with_capacity(nodes.len());
            for (node, &weight) in nodes.into_iter().zip(&bytes[5..]) {
                if weight != u8::MAX {
                    let node = node?;
                    if !leaves.iter().any(|&(n, _)| n == node) {
                        leaves.push((node, f32::from(weight) / 254.));
                    }
                }
            }
            let weight = |i: usize| f32::from(bytes[i]) / 255.;
            Some(Self {
                combat,
                anchor,
                rate,
                groups: (weight(1), weight(2), weight(3), weight(4)),
                leaves,
            })
        }

        /// A model can start walking before its first blend has been evaluated.
        fn cycle(graph: &MovementGraph, combat: bool, running: bool, rate: f32) -> Option<Self> {
            let combat = combat && graph.combat.is_some();
            let tree = graph.active(combat);
            let anchor = Self::cycle_anchor(tree, running, false)?;
            let groups = if Some(anchor) == tree.run {
                (0., 1., 0., 0.)
            } else {
                (1., 0., 1., 0.)
            };
            Some(Self {
                combat,
                anchor,
                rate,
                groups,
                leaves: vec![(anchor, 1.)],
            })
        }
    }

    pub(crate) enum MotionClip {
        Transition(i32),
        Cycle { running: bool, mix: Option<[u8; 16]> },
    }

    /// Resolve a motion order against this model. Transitions use the native handoff,
    /// with the authoritative transform taking the place of local root motion.
    pub(crate) fn show_motion(
        performer: &Performer,
        player: &mut AnimationPlayer,
        rows: &mut PlayingRows,
        clips: &mut ClipSet,
        combat: bool,
        rate: f32,
        clip: MotionClip,
    ) -> Option<()> {
        match clip {
            MotionClip::Transition(row) => {
                let node = if let Some(graph) = &performer.movement {
                    let node = graph.active(combat).transitions.get(&row)?.0;
                    clips.activate_transition_group(combat && graph.combat.is_some(), MOVE_BLEND);
                    node
                } else {
                    performer.clips.get(&row)?.0
                };
                show_transition(Some(performer), rows, player, clips, node, rate);
            }
            MotionClip::Cycle { running, mix } => {
                if let Some(graph) = &performer.movement {
                    let group = mix
                        .and_then(|m| MotionGroup::from_mix(graph, m, rate))
                        .or_else(|| MotionGroup::cycle(graph, combat, running, rate))?;
                    group.show(performer, None, player, Some(rows), Some(clips), None);
                } else {
                    let (node, _) = performer.cycle(running)?;
                    clips
                        .play_movement(rows, player, node, MOVE_BLEND)
                        .repeat()
                        .set_speed(rate);
                    clips.set_movement_leaves(&[node]);
                }
            }
        }
        Some(())
    }
}

#[cfg(feature = "coop")]
pub(crate) use sampled::{MotionClip, capture_mix, show_motion};
