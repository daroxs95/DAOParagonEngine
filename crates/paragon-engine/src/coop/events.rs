//! Forward the presentation orders already issued by the rules. Guests feed the
//! same orders to their own renderers without applying effects or firing scripts.
use bevy::{ecs::system::SystemParam, prelude::*};
use paragon_coop::PresentationEvent as Cue;
use paragon_core::{
    animation::play::{AdditivePlay, Played},
    game::effects::{
        DURATION_INSTANT, EffectData, TYPE_VISUAL_EFFECT,
        engine_adds::VfxPlace,
        visuals::{Order, VisualOrder},
    },
    gui::{
        AlertRequest, ApprovalNotice, FloatyRequest, GameMode, Interface, ItemsReceived, LevelUpNotice, QuestBanner,
        QuestNotice,
    },
    math::Vec3 as Position,
    rendering::weapon_trail::TrailsEnabled,
};

use crate::{
    vector::{ToCore, ToGlam},
    world::level::ShownArea,
};

pub(super) use super::replica::action::prepare_actions;

#[derive(Resource, Default)]
struct Pending(Vec<Cue>);

impl Pending {
    fn push(&mut self, cue: Cue) {
        if cue.valid() {
            self.0.push(cue);
        }
    }
}

pub(crate) fn install(app: &mut App) {
    app.init_resource::<Pending>().add_systems(Last, capture);
}

pub(crate) fn drain(world: &mut World) -> Vec<Cue> {
    world
        .get_resource_mut::<Pending>()
        .map_or_else(Vec::new, |mut pending| std::mem::take(&mut pending.0))
}

// UI requests live in Interface until the local view takes them. At that
// boundary we can copy the original request before any camera-dependent culling.
#[derive(SystemParam)]
pub(crate) struct Capture<'w> {
    host: Option<Res<'w, super::Hosting>>,
    mode: Option<Res<'w, State<GameMode>>>,
    pending: Option<ResMut<'w, Pending>>,
}

impl Capture<'_> {
    fn gameplay(&self) -> bool {
        self.mode.as_ref().is_none_or(|m| m.get().is_explore_or_combat())
    }

    fn active(&mut self) -> Option<&mut Pending> {
        let pending = self.pending.as_deref_mut()?;
        if self.host.as_ref().is_none_or(|h| h.players.is_empty()) {
            pending.0.clear();
            return None;
        }
        Some(pending)
    }

    pub(crate) fn floaties(&mut self, requests: &[FloatyRequest]) {
        if !self.gameplay() {
            return;
        }
        let Some(pending) = self.active() else { return };
        for request in requests {
            match *request {
                FloatyRequest::Message {
                    object,
                    ref text,
                    style,
                    colour,
                    duration,
                } => {
                    pending.push(Cue::Floaty {
                        object,
                        text: text.clone(),
                        style,
                        colour,
                        duration,
                    });
                }
                FloatyRequest::Damage { damager, target } => pending.push(Cue::Damage { damager, target }),
                FloatyRequest::Icon { .. } | FloatyRequest::Status { .. } => {}
            }
        }
    }
}

/// Read the same native messages as ui::approval and render::trails. A plot
/// script can raise these while a dialogue is still on screen. Their readers
/// must advance in every mode, even when nobody is connected.
#[derive(SystemParam)]
struct Notices<'w, 's> {
    approvals: MessageReader<'w, 's, ApprovalNotice>,
    items: MessageReader<'w, 's, ItemsReceived>,
    levels: MessageReader<'w, 's, LevelUpNotice>,
    alerts: MessageReader<'w, 's, AlertRequest>,
    quests: MessageReader<'w, 's, QuestNotice>,
    banners: MessageReader<'w, 's, QuestBanner>,
    trails: MessageReader<'w, 's, TrailsEnabled>,
}

impl Notices<'_, '_> {
    fn collect(&mut self, pending: Option<&mut Pending>) {
        let Some(pending) = pending else {
            self.approvals.clear();
            self.items.clear();
            self.levels.clear();
            self.alerts.clear();
            self.quests.clear();
            self.banners.clear();
            self.trails.clear();
            return;
        };
        for &ApprovalNotice { follower, amount } in self.approvals.read() {
            pending.push(Cue::Approval { follower, amount });
        }
        // The native notification layer coalesces all items received this frame.
        if !self.items.is_empty() {
            self.items.clear();
            pending.push(Cue::ItemsReceived);
        }
        for &LevelUpNotice { creature, set } in self.levels.read() {
            pending.push(Cue::LevelUp { creature, set });
        }
        for request in self.alerts.read() {
            if let AlertRequest::Money(amount) = *request {
                pending.push(Cue::Money { amount });
            }
        }
        for n in self.quests.read().filter(|n| n.mode != GameMode::Loading) {
            pending.push(Cue::QuestNotice {
                resref: n.resref.clone(),
                name: n.name.clone(),
                completed: n.completed,
            });
        }
        for b in self.banners.read() {
            pending.push(Cue::QuestBanner {
                resref: b.resref.clone(),
                name: b.name.clone(),
                priority: b.priority,
            });
        }
        for &TrailsEnabled { creature, on } in self.trails.read() {
            pending.push(Cue::Trails { creature, on });
        }
    }
}

fn capture(
    mut capture: Capture,
    area: Option<Res<ShownArea>>,
    mut visuals: MessageReader<VisualOrder>,
    mut overlays: MessageReader<AdditivePlay>,
    mut played: Option<MessageReader<Played>>,
    notices: Option<Notices>,
) {
    let gameplay = capture.gameplay();
    let mut pending = capture.active();
    if let Some(played) = &mut played {
        if let Some(pending) = pending.as_deref_mut().filter(|_| gameplay) {
            for &Played {
                object,
                row,
                plays,
                speed,
                blend,
                restart,
            } in played.read()
            {
                pending.push(Cue::Played {
                    object,
                    row,
                    plays,
                    speed,
                    blend,
                    restart,
                });
            }
        } else {
            played.clear();
        }
    }
    if let Some(mut notices) = notices {
        notices.collect(pending.as_deref_mut());
    }
    let Some(pending) = pending else {
        visuals.clear();
        overlays.clear();
        return;
    };
    let area = area.and_then(|shown| shown.0);
    for order in visuals.read() {
        // A cutscene supplies its own media, but it can also stop a spell
        // that was already playing when the world switched modes.
        if !gameplay && !matches!(order, VisualOrder::Visual(Order::Stop { .. })) {
            continue;
        }
        if let Some(cue) = visual(order, area) {
            pending.push(cue);
        }
    }
    if !gameplay {
        overlays.clear();
        return;
    }
    for &AdditivePlay { creature, row, force } in overlays.read() {
        pending.push(Cue::Overlay {
            object: creature,
            row,
            force,
        });
    }
}

fn visual(order: &VisualOrder, area: Option<u32>) -> Option<Cue> {
    Some(match *order {
        VisualOrder::Place(VfxPlace { object, row }) => Cue::Place { object, row },
        VisualOrder::Visual(Order::Show {
            holder: object,
            id,
            row,
        }) if Some(object) != area => Cue::Show { object, id, row },
        VisualOrder::Visual(Order::Stop {
            holder: object,
            id,
            immediate,
        }) if Some(object) != area => Cue::Stop { object, id, immediate },
        VisualOrder::Visual(Order::PlayOnce { holder, ref effect }) => {
            let object = (Some(holder) != area).then_some(holder);
            let at = if object.is_none() {
                let v = effect.script.vectors();
                Some((v.first()?.glam().to_array(), v.get(1).map_or(0.0, |v| v.to_angle())))
            } else {
                None
            };
            Cue::PlayOnce {
                object,
                at,
                id: effect.id,
                row: *effect.script.ints().first()?,
                scale: effect.visual_scale(),
                tint: effect.visual_tint().map(|[r, g, b, _]| [r, g, b]),
            }
        }
        // Lasting ground effects need the holder's saved effect for placement.
        // Object lifetime belongs to the replica, never the transient stream.
        _ => return None,
    })
}

pub(crate) fn play(world: &mut World, event: &Cue) {
    if event.valid() {
        deliver(world, event, super::replica::local_id);
    }
}

fn deliver(world: &mut World, cue: &Cue, local: fn(&World, u32) -> Option<u32>) -> Option<()> {
    match *cue {
        Cue::Played { object, plays, .. } => {
            let id = local(world, object)?;
            super::replica::action::play(world, id, object, plays)?;
        }
        Cue::Approval { follower, amount } => {
            let follower = local(world, follower)?;
            world.write_message(ApprovalNotice { follower, amount });
        }
        Cue::ItemsReceived => {
            world.write_message(ItemsReceived);
        }
        Cue::LevelUp { creature, set } => {
            let creature = local(world, creature)?;
            world.write_message(LevelUpNotice { creature, set });
        }
        Cue::Money { amount } => {
            world.write_message(AlertRequest::Money(amount));
        }
        Cue::QuestNotice {
            ref resref,
            ref name,
            completed,
        } => {
            // Only the loading mode matters to journal_alert. The host already
            // applied that check at the time the plot flag changed.
            world.write_message(QuestNotice {
                resref: resref.clone(),
                name: name.clone(),
                completed,
                mode: GameMode::Explore,
            });
        }
        Cue::QuestBanner {
            ref resref,
            ref name,
            priority,
        } => {
            world.write_message(QuestBanner {
                resref: resref.clone(),
                name: name.clone(),
                priority,
            });
        }
        Cue::Trails { creature, on } => {
            let creature = local(world, creature)?;
            world.write_message(TrailsEnabled { creature, on });
        }
        Cue::Overlay { object, row, force } => {
            let creature = local(world, object)?;
            world.write_message(AdditivePlay { creature, row, force });
        }
        Cue::Floaty {
            object,
            ref text,
            style,
            colour,
            duration,
        } => {
            let object = local(world, object)?;
            world
                .get_resource_mut::<Interface>()?
                .floaties
                .push(FloatyRequest::Message {
                    object,
                    text: text.clone(),
                    style,
                    colour,
                    duration,
                });
        }
        Cue::Damage { damager, target } => {
            let damager = local(world, damager)?;
            let target = local(world, target)?;
            world
                .get_resource_mut::<Interface>()?
                .floaties
                .push(FloatyRequest::Damage { damager, target });
        }
        Cue::Place { object, row } => {
            let object = local(world, object)?;
            world.write_message(VisualOrder::Place(VfxPlace { object, row }));
        }
        Cue::Show { object, id, row } => {
            let mapped = local(world, object)?;
            let holder = super::replica::effect_holder(world, object, id, Some(mapped))?;
            world.write_message(VisualOrder::Visual(Order::Show { holder, id, row }));
        }
        Cue::Stop { object, id, immediate } => {
            let holder = super::replica::effect_holder(world, object, id, None).or_else(|| local(world, object))?;
            world.write_message(VisualOrder::Visual(Order::Stop { holder, id, immediate }));
        }
        Cue::PlayOnce {
            object,
            id,
            row,
            at,
            scale,
            tint,
        } => {
            let holder = match object {
                Some(object) => local(world, object)?,
                None => world.get_resource::<ShownArea>()?.0?,
            };
            // Only reconstruct the fields read by render::vfx::start. This record
            // lives entirely inside the renderer message, never in an EffectList.
            let mut effect = EffectData {
                id,
                kind: TYPE_VISUAL_EFFECT,
                duration_type: DURATION_INSTANT,
                ..default()
            };
            effect.script.set_int(0, row);
            if let Some((point, yaw)) = at {
                effect
                    .script
                    .set_vectors(vec![Vec3::from_array(point).core(), Position::from_angle(yaw)]);
            }
            effect.engine.set_float(3, scale);
            if let Some([r, g, b]) = tint {
                effect.engine.set_int(4, 1);
                effect.engine.set_vector(3, Position::new(r, g, b));
            }
            world.write_message(VisualOrder::Visual(Order::PlayOnce {
                holder,
                effect: Box::new(effect),
            }));
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapped(_: &World, id: u32) -> Option<u32> {
        (id < 10).then_some(id + 100)
    }

    #[test]
    fn party_notices_use_the_native_messages_once_without_running_the_quest_or_granting_items() {
        let mut host = App::new();
        let mut guest = App::new();
        for app in [&mut host, &mut guest] {
            app.add_message::<ApprovalNotice>()
                .add_message::<ItemsReceived>()
                .add_message::<LevelUpNotice>()
                .add_message::<AlertRequest>()
                .add_message::<QuestNotice>()
                .add_message::<QuestBanner>()
                .add_message::<TrailsEnabled>();
        }
        host.init_resource::<Pending>()
            .add_systems(Update, |mut notices: Notices, mut pending: ResMut<Pending>| {
                notices.collect(Some(&mut pending));
            });
        let world = host.world_mut();
        world.write_message(ApprovalNotice {
            follower: 2,
            amount: -5,
        });
        world.write_message(ItemsReceived);
        world.write_message(ItemsReceived);
        world.write_message(LevelUpNotice { creature: 3, set: true });
        world.write_message(AlertRequest::Money(250));
        for mode in [GameMode::Loading, GameMode::Dialog] {
            world.write_message(QuestNotice {
                resref: "q_1".into(),
                name: "Guard".into(),
                completed: true,
                mode,
            });
        }
        let banner = QuestBanner {
            resref: "q_2".into(),
            name: "Castle".into(),
            priority: 2,
        };
        world.write_message(banner.clone());
        world.write_message(TrailsEnabled { creature: 2, on: true });
        host.update();
        let events = drain(host.world_mut());
        assert_eq!(events.len(), 7);
        host.update();
        assert!(drain(host.world_mut()).is_empty());
        let world = guest.world_mut();
        for event in events {
            assert!(!event.transient());
            assert!(deliver(world, &event, mapped).is_some());
        }
        fn take<M: Message>(world: &mut World) -> Vec<M> {
            world.resource_mut::<Messages<M>>().drain().collect()
        }
        assert_eq!(
            take::<ApprovalNotice>(world),
            [ApprovalNotice {
                follower: 102,
                amount: -5
            }]
        );
        assert_eq!(take::<ItemsReceived>(world), [ItemsReceived]);
        assert_eq!(
            take::<LevelUpNotice>(world),
            [LevelUpNotice {
                creature: 103,
                set: true
            }]
        );
        assert_eq!(take::<AlertRequest>(world), [AlertRequest::Money(250)]);
        assert_eq!(
            take::<QuestNotice>(world),
            [QuestNotice {
                resref: "q_1".into(),
                name: "Guard".into(),
                completed: true,
                mode: GameMode::Explore
            }]
        );
        assert_eq!(take::<QuestBanner>(world), [banner]);
        assert_eq!(
            take::<TrailsEnabled>(world),
            [TrailsEnabled {
                creature: 102,
                on: true
            }]
        );
    }

    #[test]
    fn native_hit_orders_resolve_local_objects_and_are_not_echoed_by_guests() {
        let mut app = App::new();
        app.add_message::<VisualOrder>()
            .add_message::<AdditivePlay>()
            .init_resource::<Interface>();
        install(&mut app);
        let world = app.world_mut();
        let hit = Cue::Floaty {
            object: 2,
            text: "37".into(),
            style: 2,
            colour: 0xff0000,
            duration: 1.0,
        };
        for cue in [
            hit.clone(),
            hit,
            Cue::Damage { damager: 1, target: 2 },
            Cue::Overlay {
                object: 2,
                row: 76,
                force: true,
            },
            Cue::Show {
                object: 2,
                id: 33,
                row: 421,
            },
            Cue::Stop {
                object: 2,
                id: 33,
                immediate: false,
            },
        ] {
            assert!(deliver(world, &cue, mapped).is_some());
        }
        assert!(deliver(world, &Cue::Damage { damager: 1, target: 11 }, mapped).is_none());
        let requests = &world.resource::<Interface>().floaties;
        assert_eq!(requests.len(), 3);
        assert!(matches!(&requests[0], FloatyRequest::Message { object: 102, text, style: 2, .. } if text == "37"));
        assert!(matches!(
            &requests[2],
            FloatyRequest::Damage {
                damager: 101,
                target: 102
            }
        ));
        app.update();
        let world = app.world_mut();
        assert!(drain(world).is_empty());
        // The extra reader must leave the native renderers' messages intact.
        assert_eq!(
            world
                .resource_mut::<Messages<AdditivePlay>>()
                .drain()
                .collect::<Vec<_>>(),
            [AdditivePlay {
                creature: 102,
                row: 76,
                force: true
            }]
        );
        assert_eq!(
            world
                .resource_mut::<Messages<VisualOrder>>()
                .drain()
                .collect::<Vec<_>>(),
            [
                VisualOrder::Visual(Order::Show {
                    holder: 102,
                    id: 33,
                    row: 421
                }),
                VisualOrder::Visual(Order::Stop {
                    holder: 102,
                    id: 33,
                    immediate: false
                }),
            ]
        );
    }

    #[test]
    fn a_stop_finds_its_original_holder_after_interest_changes_only_within_the_same_checkpoint() {
        let mut world = World::new();
        world.init_resource::<Messages<VisualOrder>>();
        let show = Cue::Show {
            object: 2,
            id: 33,
            row: 421,
        };
        let stop = Cue::Stop {
            object: 2,
            id: 33,
            immediate: false,
        };
        assert!(deliver(&mut world, &show, mapped).is_some());
        assert!(deliver(&mut world, &stop, |_, _| None).is_some());
        assert!(deliver(&mut world, &stop, |_, _| None).is_none());
        assert!(deliver(&mut world, &show, mapped).is_some());
        super::super::replica::reset(&mut world);
        assert!(deliver(&mut world, &stop, |_, _| None).is_none());
    }

    #[test]
    fn instant_spell_preserves_placement_and_look_across_different_area_ids() {
        let mut world = World::new();
        world.init_resource::<Messages<VisualOrder>>();
        world.insert_resource(ShownArea(Some(77)));
        let mut effect = EffectData { id: 9, ..default() };
        effect.script.set_int(0, 381);
        effect
            .script
            .set_vectors(vec![Position::new(1.0, 2.0, 3.0), Position::from_angle(45.0)]);
        effect.engine.set_float(3, 1.25);
        effect.engine.set_int(4, 1);
        effect.engine.set_vector(3, Position::new(0.0, 1.0, 0.5));
        let order = VisualOrder::Visual(Order::PlayOnce {
            holder: 40,
            effect: Box::new(effect),
        });
        let cue = visual(&order, Some(40)).unwrap();
        assert!(cue.valid());
        play(&mut world, &cue);
        let order = world.resource_mut::<Messages<VisualOrder>>().drain().next().unwrap();
        let VisualOrder::Visual(Order::PlayOnce { holder, effect }) = order else {
            panic!()
        };
        assert_eq!(holder, 77);
        assert_eq!(effect.id, 9);
        assert_eq!(effect.script.ints(), &[381]);
        assert_eq!(effect.script.vectors()[0], Position::new(1.0, 2.0, 3.0));
        assert!((effect.script.vectors()[1].to_angle() - 45.0).abs() < 0.001);
        assert_eq!(effect.visual_scale(), 1.25);
        assert_eq!(effect.visual_tint(), Some([0.0, 1.0, 0.5, 1.0]));
    }
}
