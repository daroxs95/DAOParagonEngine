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
            slot: Some(11),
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
    ] {
        assert!(!input.valid());
    }
    let mut value = serde_json::to_value(Input::default()).unwrap();
    value["actor"] = 1.into();
    assert!(serde_json::from_value::<Input>(value).is_err());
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
