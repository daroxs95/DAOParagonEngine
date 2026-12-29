use super::*;
use std::net::Ipv4Addr;

#[test]
fn invites_only_allow_fixed_private_endpoints() {
    for ip in [Ipv4Addr::LOCALHOST, Ipv4Addr::new(100, 77, 8, 2)] {
        let i = Invite::new(ip).unwrap();
        assert_eq!(Invite::parse(&i.code()).unwrap().ip, ip);
        assert!(Invite::parse(&(i.code() + "x")).is_err());
        assert_ne!(i.code(), Invite::new(ip).unwrap().code());
    }
    for ip in [
        "127.0.0.2",
        "100.63.255.255",
        "100.128.0.1",
        "0.0.0.0",
        "1.1.1.1",
        "game.invalid",
    ] {
        assert!(Invite::parse(&format!("DAO2:{ip}:{}", "a".repeat(64))).is_err());
    }
}

#[test]
fn controls_reject_unbounded_fields_and_injected_targets() {
    for input in [
        Input {
            x: f32::INFINITY,
            ..Input::default()
        },
        Input {
            y: 1.1,
            ..Input::default()
        },
        Input {
            yaw: f32::NAN,
            ..Input::default()
        },
        Input {
            ability: true,
            slot: Some(QUICKSLOTS + 1),
            ..Input::default()
        },
        Input {
            ability: true,
            slot: Some(0),
            ..Input::default()
        },
        Input {
            slot: Some(1),
            ..Input::default()
        },
        Input {
            companion: Some(0),
            ..Input::default()
        },
        Input {
            companion: Some(5),
            ..Input::default()
        },
        Input {
            next: true,
            companion: Some(2),
            ..Input::default()
        },
    ] {
        assert!(!input.valid());
    }
    for field in ["actor", "modes", "cooldowns", "aim"] {
        let mut value = serde_json::to_value(Input::default()).unwrap();
        value[field] = 1.into();
        assert!(serde_json::from_value::<Input>(value).is_err());
    }
}

#[test]
fn tactical_pause_requests_are_independent_one_shot_states() {
    let now = Instant::now();
    let mut keys = Controls::default();
    let request = |state| Input {
        pause: Some(state),
        caster: Some(4),
        ..Input::default()
    };
    keys.accept(request(true), now);
    keys.accept(Input::default(), now);
    let pause = keys.poll(now);
    assert_eq!((pause.pause, pause.caster), (Some(true), Some(4)));
    assert!(keys.poll(now).pause.is_none());
    keys.accept(request(true), now);
    keys.accept(request(false), now);
    keys.accept(
        Input {
            ability: true,
            caster: Some(4),
            slot: Some(6),
            ..Input::default()
        },
        now,
    );
    let sent = keys.poll(now);
    assert!(sent.pause == Some(false) && sent.slot == Some(6));
    assert!(keys.poll(now).pause.is_none());
    keys.accept(request(true), now);
    keys.accept(
        Input {
            caster: Some(5),
            attack: true,
            ..Input::default()
        },
        now,
    );
    let other = keys.poll(now);
    assert!(other.attack && other.caster == Some(5) && other.pause.is_none());
    keys.accept(request(true), now);
    keys.accept(Input::default(), now + STALE);
    assert!(keys.poll(now + STALE).pause.is_none());
}

#[test]
fn gear_and_world_clicks_are_bound_to_the_acting_party_member() {
    let gear = GearAction::Equip {
        item: 17,
        marker: 91,
        slot: u8::MAX,
    };
    let equip = Input {
        seq: 75,
        caster: Some(22),
        gear: Some(gear),
        ..Input::default()
    };
    let click = Input {
        caster: Some(10),
        interact: Some(81),
        ..Input::default()
    };
    let now = Instant::now();
    let mut keys = Controls::default();
    for request in [click, equip] {
        assert!(request.valid());
        assert!(
            !Input {
                caster: None,
                ..request
            }
            .valid()
        );
        assert!(
            !Input {
                attack: true,
                ..request
            }
            .valid()
        );
        keys.accept(request, now);
        keys.accept(Input::default(), now);
        let sent = keys.poll(now);
        assert_eq!(sent.caster, request.caster);
        assert_eq!(sent.gear, request.gear);
        assert_eq!(sent.seq, request.seq);
        assert_eq!(sent.interact, request.interact);
        let idle = keys.poll(now);
        assert!(idle.gear.is_none() && idle.interact.is_none() && idle.caster.is_none());
        assert_eq!(idle.seq, 0);
        keys.accept(request, now);
        let late = keys.poll(now + STALE);
        assert!(late.gear.is_none() && late.interact.is_none());
        assert_eq!(late.seq, 0);
    }
    assert!(
        !Input {
            gear: Some(gear),
            ..click
        }
        .valid()
    );
    assert!(
        !Input {
            interact: Some(0),
            ..click
        }
        .valid()
    );
}

#[test]
fn ground_clicks_expire_and_apply_once_to_the_expected_actor() {
    let order = Input {
        caster: Some(19),
        walk: Some([31.2, -15., 0.]),
        pause: Some(true),
        ..Input::default()
    };
    assert!(order.valid());
    for bad in [f32::NAN, f32::INFINITY, -1_000_001.] {
        assert!(
            !Input {
                walk: Some([1., bad, 2.]),
                ..order
            }
            .valid()
        );
    }
    assert!(!Input { caster: None, ..order }.valid());
    assert!(
        !Input {
            interact: Some(7),
            ..order
        }
        .valid()
    );
    let now = Instant::now();
    let mut keys = Controls::default();
    keys.accept(
        Input {
            caster: Some(12),
            interact: Some(3),
            ..Input::default()
        },
        now,
    );
    keys.accept(order, now);
    keys.accept(Input::default(), now);
    let queued = keys.poll(now);
    assert!(queued.valid() && queued.pause == Some(true) && queued.interact.is_none());
    assert_eq!((queued.walk, queued.caster), (order.walk, order.caster));
    assert!(keys.poll(now).walk.is_none());
    keys.accept(order, now);
    assert!(keys.poll(now + STALE).walk.is_none());
}

#[test]
fn character_requests_bound_items_slots_and_spending() {
    let plan = |points, ability, specialization| GearAction::LevelUp {
        attributes: [points; 6],
        abilities: [ability; 16],
        specialization,
    };
    let slot = |slot, ability, item| GearAction::Quickslot { slot, ability, item };
    let equip = |item, marker, slot| GearAction::Equip { item, marker, slot };
    let item = Some((1, u64::MAX));
    for valid in [
        GearAction::SwapWeapons,
        GearAction::AutoLevelUp,
        GearAction::SetAutoLevel { enabled: false },
        GearAction::SetAutoLevel { enabled: true },
        GearAction::Unequip { item: 10, marker: 55 },
        plan(100, 0, MAX_TALENT_ID),
        equip(2, 1, 19),
        slot(0, 0, None),
        slot(QUICKSLOTS - 1, MAX_TALENT_ID, item),
    ] {
        assert!(valid.valid());
    }
    for invalid in [
        plan(101, 2, 1),
        plan(0, -1, 1),
        plan(0, 1, MAX_TALENT_ID + 1),
        equip(0, 1, 0),
        equip(1, 0, 255),
        equip(1, 1, 20),
        slot(QUICKSLOTS, 1, item),
        slot(0, 0, item),
        slot(0, 1, Some((u32::MAX, 1))),
        slot(0, 1, Some((1, 0))),
    ] {
        assert!(!invalid.valid());
    }
}

#[test]
fn typed_picks_and_direct_attacks_require_valid_bounds() {
    let caster = Some(8);
    let pick = Input {
        caster,
        pick: Some((1, AimPick::Object(7))),
        ..Input::default()
    };
    assert!(pick.valid());
    for bad in [
        (0, AimPick::Cancel),
        (1, AimPick::Object(0)),
        (1, AimPick::Object(u32::MAX)),
        (1, AimPick::Point([f32::NAN, 1., 2.])),
        (1, AimPick::Point([1., f32::INFINITY, 2.])),
        (1, AimPick::Point([1., 2., -1_000_001.])),
    ] {
        assert!(
            !Input {
                pick: Some(bad),
                ..pick
            }
            .valid()
        );
    }
    for invalid in [
        Input { attack: true, ..pick },
        Input { ability: true, ..pick },
        Input {
            force_self: true,
            ..pick
        },
        Input {
            caster: Some(0),
            ..pick
        },
        Input {
            attack_target: Some(7),
            ..pick
        },
        Input {
            attack: true,
            attack_target: Some(u32::MAX),
            ..Input::default()
        },
    ] {
        assert!(!invalid.valid());
    }
}

#[test]
fn an_action_keeps_its_own_caster_and_target_exactly_once() {
    let now = Instant::now();
    let mut keys = Controls::default();
    let cast = Input {
        caster: Some(8),
        ability: true,
        slot: Some(QUICKSLOTS),
        force_self: true,
        ..Input::default()
    };
    let attack = Input {
        caster: Some(7),
        attack: true,
        attack_target: Some(31),
        ..Input::default()
    };
    keys.accept(attack, now);
    keys.accept(cast, now);
    keys.accept(Input::default(), now);
    let sent = keys.poll(now);
    assert!(sent.valid() && sent.ability && sent.force_self && !sent.attack && sent.attack_target.is_none());
    assert_eq!((sent.caster, sent.slot), (cast.caster, cast.slot));
    let idle = keys.poll(now);
    assert!(idle.caster.is_none() && !idle.force_self && idle.slot.is_none());
    for target in [AimPick::Cancel, AimPick::Object(8), AimPick::Point([0., -3.2, 55.])] {
        let pick = Input {
            caster: Some(8),
            pick: Some((23, target)),
            ..Input::default()
        };
        keys.accept(cast, now);
        keys.accept(pick, now);
        keys.accept(Input::default(), now);
        let cast_first = keys.poll(now);
        assert!(cast_first.valid() && cast_first.ability && cast_first.force_self && cast_first.pick.is_none());
        assert_eq!((cast_first.caster, cast_first.slot), (cast.caster, cast.slot));
        let sent = keys.poll(now);
        assert!(sent.valid() && !sent.ability && !sent.force_self && sent.slot.is_none());
        assert_eq!((sent.caster, sent.pick), (pick.caster, pick.pick));
        let idle = keys.poll(now);
        assert!(idle.pick.is_none() && idle.caster.is_none());
        keys.accept(pick, now);
        keys.accept(attack, now);
        let sent = keys.poll(now);
        assert!(sent.valid() && sent.attack && sent.pick.is_none());
        assert_eq!((sent.caster, sent.attack_target), (attack.caster, attack.attack_target));
        assert!(keys.poll(now).attack_target.is_none());
        keys.accept(pick, now);
        keys.accept(Input::default(), now + STALE);
        let expired = keys.poll(now + STALE);
        assert!(expired.pick.is_none() && expired.caster.is_none());
    }
}

#[test]
fn talent_requests_are_bounded_exclusive_and_consumed_once() {
    let talent = Input {
        ability: true,
        talent: Some(300_100),
        ..Input::default()
    };
    assert!(talent.valid());
    assert!(
        !Input {
            ability: false,
            ..talent
        }
        .valid()
    );
    assert!(
        !Input {
            slot: Some(1),
            ..talent
        }
        .valid()
    );
    for id in [i32::MIN, -1, 0, MAX_TALENT_ID + 1, i32::MAX] {
        assert!(
            !Input {
                talent: Some(id),
                ..talent
            }
            .valid()
        );
    }
    let slot = Input {
        ability: true,
        slot: Some(9),
        ..Input::default()
    };
    let now = Instant::now();
    let mut keys = Controls::default();
    keys.accept(slot, now);
    keys.accept(talent, now);
    keys.accept(Input::default(), now);
    let slot_first = keys.poll(now);
    assert!(slot_first.valid() && slot_first.slot == slot.slot && slot_first.talent.is_none());
    let book = keys.poll(now);
    assert!(book.valid() && book.ability && book.talent == talent.talent && book.slot.is_none());
    keys.accept(talent, now);
    assert_eq!(keys.poll(now).talent, talent.talent);
    assert_eq!(keys.poll(now).talent, None);
    keys.accept(talent, now);
    keys.accept(slot, now);
    let talent_first = keys.poll(now);
    assert!(talent_first.valid() && talent_first.talent == talent.talent && talent_first.slot.is_none());
    let bar = keys.poll(now);
    assert!(bar.valid() && bar.ability && bar.slot == slot.slot && bar.talent.is_none());
    keys.accept(talent, now);
    let late = keys.poll(now + STALE);
    assert!(!late.ability && late.talent.is_none());
}

#[test]
fn group_mask_only_addresses_the_four_party_bar_slots() {
    for mask in 0..=u8::MAX {
        let group = Input {
            selection: Some(mask),
            ..Input::default()
        };
        assert_eq!(group.valid(), (1..=15).contains(&mask));
        assert!(!Input { next: true, ..group }.valid());
        assert!(
            !Input {
                companion: Some(1),
                ..group
            }
            .valid()
        );
    }
}

#[test]
fn select_all_is_an_exclusive_one_shot_switch() {
    let toggle = Input {
        toggle_all: true,
        ..Input::default()
    };
    assert!(toggle.valid() && toggle.changes_party());
    for mixed in [
        Input { next: true, ..toggle },
        Input {
            companion: Some(2),
            ..toggle
        },
        Input {
            selection: Some(0b0110),
            ..toggle
        },
    ] {
        assert!(!mixed.valid());
    }
    let now = Instant::now();
    let mut keys = Controls::default();
    keys.accept(toggle, now);
    keys.accept(Input::default(), now);
    assert!(keys.poll(now).toggle_all);
    assert!(!keys.poll(now).changes_party());
    keys.accept(toggle, now);
    assert!(!keys.poll(now + STALE).changes_party());
}

#[test]
fn group_changes_do_not_retarget_orders_or_repeat_after_a_neutral_frame() {
    let now = Instant::now();
    let mut keys = Controls::default();
    let group = Input {
        selection: Some(0b1010),
        ..Input::default()
    };
    keys.accept(
        Input {
            caster: Some(7),
            walk: Some([10., 2., 0.]),
            pause: Some(true),
            cycle_enemy: true,
            ..Input::default()
        },
        now,
    );
    keys.accept(group, now);
    keys.accept(Input::default(), now);
    let changed = keys.poll(now);
    assert!(changed.valid() && changed.selection == group.selection);
    assert!(changed.walk.is_none() && changed.pause.is_none() && !changed.cycle_enemy);
    let idle = keys.poll(now);
    assert!(idle.selection.is_none() && idle.walk.is_none() && idle.pause.is_none() && !idle.cycle_enemy);

    keys.accept(group, now);
    keys.accept(
        Input {
            caster: Some(8),
            attack: true,
            attack_target: Some(21),
            ..Input::default()
        },
        now,
    );
    let first = keys.poll(now);
    assert_eq!(first.selection, group.selection);
    assert!(!first.attack && first.caster.is_none());
    let order = keys.poll(now);
    assert!(order.valid() && order.selection.is_none() && order.attack);
    assert_eq!((order.caster, order.attack_target), (Some(8), Some(21)));
    assert!(!keys.poll(now).attack);
}

#[test]
fn shift_only_modifies_a_companion_or_group_selection() {
    let shift = Input {
        inclusive: true,
        ..Input::default()
    };
    assert!(!shift.valid());
    assert!(!Input { next: true, ..shift }.valid());
    assert!(
        !Input {
            toggle_all: true,
            ..shift
        }
        .valid()
    );
    assert!(
        !Input {
            attack: true,
            caster: Some(7),
            ..shift
        }
        .valid()
    );
}

#[test]
fn rapid_party_changes_arrive_in_order_across_both_control_queues() {
    let now = Instant::now();
    let mut guest = Controls::default();
    let mut host = Controls::default();
    let idle = Input::default();
    let changes = [
        Input {
            companion: Some(2),
            ..idle
        },
        Input {
            companion: Some(4),
            inclusive: true,
            ..idle
        },
        Input {
            selection: Some(0b0101),
            inclusive: true,
            ..idle
        },
        Input {
            toggle_all: true,
            ..idle
        },
        Input {
            toggle_all: true,
            ..idle
        },
        Input { next: true, ..idle },
    ];
    for change in changes {
        assert!(change.valid());
        guest.accept(change, now);
        guest.accept(idle, now);
    }
    for _ in 0..changes.len() {
        let sent = guest.poll(now);
        assert!(sent.valid());
        host.accept(sent, now);
    }
    assert!(!guest.poll(now).changes_party());
    for expected in changes {
        let received = host.poll(now);
        assert!(received.valid());
        assert_eq!(received.companion, expected.companion);
        assert_eq!(received.selection, expected.selection);
        assert_eq!(received.inclusive, expected.inclusive);
        assert_eq!(received.toggle_all, expected.toggle_all);
        assert_eq!(received.next, expected.next);
    }
    assert!(!host.poll(now).changes_party());
}

#[test]
fn party_queue_preserves_earlier_taps_on_overflow_and_releases_stale_slots() {
    let now = Instant::now();
    let mut keys = Controls::default();
    let cycle = Input {
        next: true,
        ..Input::default()
    };
    let direct = Input {
        companion: Some(4),
        ..Input::default()
    };
    for _ in 0..MAX_COMMANDS {
        keys.accept(cycle, now);
    }
    keys.accept(direct, now);
    for _ in 0..MAX_COMMANDS {
        assert!(keys.poll(now).next);
    }
    assert!(!keys.poll(now).changes_party());
    for _ in 0..MAX_COMMANDS {
        keys.accept(cycle, now);
    }
    keys.accept(direct, now + STALE);
    assert_eq!(keys.poll(now + STALE).companion, Some(4));
    keys.accept(cycle, now + STALE);
    keys.accept(direct, now + STALE);
    assert!(!keys.poll(now + STALE * 2).changes_party());
}

#[test]
fn axes_follow_the_guest_camera_and_taps_are_exactly_once() {
    let now = Instant::now();
    let mut keys = Controls::default();
    let mut held = Input {
        y: 1.,
        yaw: std::f32::consts::FRAC_PI_2,
        ..Input::default()
    };
    assert!((held.direction()[1] - 1.).abs() < 1e-5);
    held.x = 1.;
    let [x, y] = held.direction();
    assert!((x.hypot(y) - 1.).abs() < 1e-5);
    keys.accept(
        Input {
            ability: true,
            slot: Some(8),
            cycle_enemy: true,
            ..held
        },
        now,
    );
    keys.accept(held, now);
    let first = keys.poll(now);
    assert_eq!(first.slot, Some(8));
    assert!(first.cycle_enemy);
    let second = keys.poll(now);
    assert!(!second.ability && !second.cycle_enemy && second.slot.is_none() && second.y == 1.);
    keys.accept(
        Input {
            next: true,
            attack: true,
            ..held
        },
        now,
    );
    keys.accept(held, now + STALE);
    let late = keys.poll(now + STALE);
    assert!(!late.next && !late.attack);
    assert_eq!(keys.poll(now + STALE * 3).y, 0.);
}

#[test]
fn rapid_orders_survive_both_polls_with_the_latest_axes_and_original_targets() {
    let now = Instant::now();
    let mut guest = Controls::default();
    let mut host = Controls::default();
    let order = Input {
        caster: Some(19),
        y: 1.,
        ..Input::default()
    };
    let actions = [
        Input {
            attack: true,
            attack_target: Some(30),
            ..order
        },
        Input {
            attack: true,
            attack_target: Some(31),
            ..order
        },
        Input {
            cycle_enemy: true,
            ..Input::default()
        },
        Input {
            cycle_enemy: true,
            ..Input::default()
        },
        Input {
            walk: Some([10., 4., 1.]),
            ..order
        },
        Input {
            seq: 72,
            gear: Some(GearAction::Equip {
                item: 17,
                marker: 91,
                slot: u8::MAX,
            }),
            ..order
        },
    ];
    for action in actions {
        guest.accept(action, now);
    }
    let moving = Input {
        x: -0.5,
        yaw: 1.,
        zoom: 4.,
        ..Input::default()
    };
    guest.accept(moving, now);
    for _ in 0..actions.len() {
        let next = guest.poll(now);
        assert!(next.valid());
        assert_eq!((next.x, next.y, next.yaw, next.zoom), (-0.5, 0., 1., 4.));
        host.accept(next, now);
    }
    host.accept(Input::default(), now);
    for expected in actions {
        let sent = host.poll(now);
        assert!(sent.valid());
        assert_eq!((sent.x, sent.y), (0., 0.));
        assert_eq!((sent.attack_target, sent.walk), (expected.attack_target, expected.walk));
        assert_eq!((sent.caster, sent.cycle_enemy), (expected.caster, expected.cycle_enemy));
        assert_eq!((sent.gear, sent.seq), (expected.gear, expected.seq));
    }
    for keys in [&mut guest, &mut host] {
        let idle = keys.poll(now);
        assert!(!idle.cycle_enemy && idle.action_count() == 0 && idle.seq == 0);
    }
}

#[test]
fn buffered_commands_expire_individually_and_clear_on_ownership_or_prompt_changes() {
    let now = Instant::now();
    let mut keys = Controls::default();
    let click = |actor, target| Input {
        caster: Some(actor),
        interact: Some(target),
        ..Input::default()
    };
    keys.accept(click(7, 1), now);
    keys.accept(click(7, 2), now + STALE / 2);
    assert_eq!(keys.poll(now + STALE).interact, Some(2));

    let later = now + STALE;
    keys.accept(click(7, 3), later);
    keys.accept(
        Input {
            cycle_enemy: true,
            ..Input::default()
        },
        later,
    );
    keys.accept(click(7, 4), later);
    keys.accept(click(8, 5), later);
    let next = keys.poll(later);
    assert_eq!((next.caster, next.interact), (Some(8), Some(5)));
    assert!(!next.cycle_enemy);
    assert!(keys.poll(later).interact.is_none());
    keys.accept(click(8, 6), later);
    for reply in [(1, 1), (2, 1), (2, 3)] {
        keys.accept(
            Input {
                reply: Some(reply),
                ..Input::default()
            },
            later,
        );
    }
    assert_eq!(keys.poll(later).reply, Some((2, 1)));
    assert_eq!(keys.poll(later).reply, Some((2, 3)));
    assert_eq!(keys.poll(later).action_count(), 0);
}
