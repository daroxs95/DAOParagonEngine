//! A play is ordered by the host body's wrapping counter, shared by events and recovery frames.
//! The transport already bounds the batch and discards it when the checkpoint epoch changes.
use super::{Played, PlayingRows, Replica, Snapshot, World, ensure_replica, generation, rules};
use crate::coop::scene::Playback;
use paragon_coop::PresentationEvent;

pub(super) fn newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// Stage this poll's plays before snapshot recovery. Delivery still follows the original event
/// order, after the snapshot maps the host's actors to local bodies and sets their stances.
pub(in crate::coop) fn prepare_actions(world: &mut World, state: &Snapshot, cues: &[PresentationEvent]) {
    ensure_replica(world);
    let scene = state.scene.is_some() || world.contains_resource::<Playback>();
    let replica = &mut *world.resource_mut::<Replica>();
    replica.actions.clear();
    if scene || state.units.is_empty() || cues.is_empty() {
        return;
    }
    for cue in cues {
        let PresentationEvent::Played {
            object,
            row,
            plays,
            speed,
            blend,
            restart,
        } = *cue
        else {
            continue;
        };
        let Some(unit) = state.units.iter().find(|u| u.id == object) else {
            continue;
        };
        if !cue.valid()
            || unit.transition
            || (unit.moving && matches!(unit.action, 0 | 56 | 70))
            || (unit.dead && row <= 1)
            || (plays == unit.plays && row != unit.action)
        {
            continue;
        }
        let previous = replica
            .actions
            .get(&object)
            .and_then(|queue| queue.back())
            .map(|p| p.plays)
            .or_else(|| {
                replica
                    .poses
                    .values()
                    .find(|p| p.host == object && p.row != 0)
                    .map(|p| p.plays)
            });
        if previous.map_or_else(|| newer(unit.plays, plays), |last| !newer(plays, last)) {
            continue;
        }
        replica.actions.entry(object).or_default().push_back(Played {
            object,
            row,
            plays,
            speed,
            blend,
            restart,
        });
    }
    // Keep successive new actions in the batch, but never end on a play overtaken by a newer
    // recovery snapshot. The latter also covers joining or returning after an obscured scene.
    replica.actions.retain(|host, queue| {
        state.units.iter().any(|u| {
            u.id == *host
                && queue
                    .back()
                    .is_some_and(|p| p.plays == u.plays || newer(p.plays, u.plays))
        })
    });
}

/// Only a prepared, current-epoch order can reach the renderer. Do not call gameplay's Play:
/// that would also start root motion, affect synced pairs and use the local random stream.
pub(in crate::coop) fn play(world: &mut World, id: u32, host: u32, plays: u32) -> Option<()> {
    if world.contains_resource::<Playback>() {
        return None;
    }
    let epoch = generation(world);
    let mut order = {
        let replica = &mut *world.get_resource_mut::<Replica>()?;
        if replica.generation != epoch {
            return None;
        }
        let queue = replica.actions.get_mut(&host)?;
        if queue.front()?.plays != plays {
            return None;
        }
        let order = queue.pop_front()?;
        let pose = replica.poses.get_mut(&id).filter(|p| p.host == host && p.row != 0)?;
        let unit = replica.frame.as_ref()?.units.iter().find(|u| u.id == host)?;
        pose.row = order.row;
        pose.plays = plays;
        pose.speed = order.speed;
        pose.transition = false;
        pose.ahead_of_snapshot = newer(plays, unit.plays);
        order
    };
    order.object = id;
    rules::with_tables(world, |game| {
        let entity = game.world.entity_of(id)?;
        game.world
            .ecs_mut()
            .get_mut::<PlayingRows>(entity)?
            .play(order.row, Some(game.tables));
        game.world.ecs_mut().write_message(order);
        Some(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coop::{events, replica};
    use bevy::prelude::Messages;
    use paragon_core::{
        math::Vec3,
        world::{World as Rules, state::object::ObjectType},
    };
    use std::sync::Arc;

    const HOST: u32 = 947;

    fn setup() -> (Rules, u32, Snapshot) {
        let mut game = Rules::default();
        let area = game.add(ObjectType::Area, "field", "field", game.module(), Vec3::ZERO);
        let hero = game.hero();
        game.put_in_area(hero, area);
        let local = game.add(ObjectType::Creature, "guard", "guard.utc", area, Vec3::ZERO);
        for id in [hero, local] {
            game.store_property(id, replica::HEALTH, replica::PropertyValue::Current, 20.0);
        }
        game.insert_part(local, PlayingRows::default());
        game.ecs_mut().init_resource::<Messages<Played>>();
        let mut state = replica::capture(game.ecs(), Some(hero), false).unwrap();
        let actor = state.units.iter_mut().find(|u| u.id == local).unwrap();
        actor.id = HOST;
        actor.action = 120;
        actor.plays = 5;
        actor.dead = false;
        (game, local, state)
    }

    fn event(row: i32, plays: u32) -> PresentationEvent {
        PresentationEvent::Played {
            object: HOST,
            row,
            plays,
            speed: 1.25,
            blend: 3.75,
            restart: false,
        }
    }

    fn frame(game: &mut Rules, state: &Snapshot, cues: &[PresentationEvent]) -> Vec<Played> {
        let world = game.ecs_mut();
        prepare_actions(world, state, cues);
        replica::apply_frame(world, &Arc::new(state.clone())).unwrap();
        for cue in cues {
            events::play(world, cue);
        }
        let local = replica::local_id(world, HOST).unwrap();
        world
            .resource_mut::<Messages<Played>>()
            .drain()
            .filter(|p| p.object == local)
            .collect()
    }

    #[test]
    fn native_actions_preserve_generation_order_and_flags_without_replaying_recovery() {
        let (mut game, id, mut state) = setup();
        let play = event(120, 5);
        let first = frame(&mut game, &state, &[play.clone(), play.clone()]);
        assert_eq!(
            first,
            [Played {
                object: id,
                row: 120,
                speed: 1.25,
                blend: 3.75,
                restart: false,
                plays: 5
            }]
        );
        assert!(frame(&mut game, &state, &[play]).is_empty());
        assert!(frame(&mut game, &state, &[]).is_empty());
        let unit = state.units.iter_mut().find(|u| u.id == HOST).unwrap();
        unit.plays = 7;
        let shown = frame(&mut game, &state, &[event(121, 6), event(120, 7), event(121, 6)]);
        assert_eq!(
            shown.iter().map(|p| (p.row, p.plays)).collect::<Vec<_>>(),
            [(121, 6), (120, 7)]
        );
        assert_eq!(game.playing(id), Some(120));
        state.units.iter_mut().find(|u| u.id == HOST).unwrap().plays = 8;
        assert_eq!(frame(&mut game, &state, &[]).len(), 1);
        assert!(frame(&mut game, &state, &[event(120, 8)]).is_empty());
        assert_eq!(frame(&mut game, &state, &[event(121, 9)])[0].row, 121);
        assert!(
            frame(&mut game, &state, &[]).is_empty(),
            "old world rewound an early play"
        );
        let unit = state.units.iter_mut().find(|u| u.id == HOST).unwrap();
        unit.plays = 9;
        unit.action = 121;
        assert!(frame(&mut game, &state, &[]).is_empty());
        assert!(newer(0, u32::MAX));
        assert!(!newer(u32::MAX, 0));
    }

    #[test]
    fn queued_plays_yield_to_motion_scenes_and_checkpoint_replacement() {
        let (mut game, id, mut state) = setup();
        frame(&mut game, &state, &[]);
        let world = game.ecs_mut();
        let cue = event(120, 6);
        let queue = |w: &mut World, state: &Snapshot| {
            prepare_actions(w, state, std::slice::from_ref(&cue));
            !w.resource::<Replica>().actions.is_empty()
        };
        assert!(queue(world, &state));
        world.init_resource::<Playback>();
        assert!(!queue(world, &state));
        world.remove_resource::<Playback>();
        let unit = state.units.iter_mut().find(|u| u.id == HOST).unwrap();
        unit.moving = true;
        unit.action = 70;
        assert!(!queue(world, &state));
        let unit = state.units.iter_mut().find(|u| u.id == HOST).unwrap();
        unit.moving = false;
        unit.transition = true;
        assert!(!queue(world, &state));
        state.units.iter_mut().find(|u| u.id == HOST).unwrap().transition = false;
        assert!(queue(world, &state));
        world.insert_resource(rules::RulesReplaced(1));
        assert_eq!(play(world, id, HOST, 6), None);
        assert!(world.resource::<Messages<Played>>().is_empty());
    }
}
