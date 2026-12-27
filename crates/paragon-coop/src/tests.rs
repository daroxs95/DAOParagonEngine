use super::*;

#[test]
fn rejects_untrusted_fields_and_bad_values() {
    let packet = r#"{"seq":1,"x":1,"y":0,"yaw":0,"zoom":6,"attack":false,"next":false,"ability":false}"#;
    assert!(serde_json::from_str::<Input>(packet).unwrap().valid());
    let unexpected = packet.replace("\"seq\":1", "\"seq\":1,\"actor\":123");
    assert!(serde_json::from_str::<Input>(&unexpected).is_err());
    for x in [1.01, -8.0, f32::NAN, f32::INFINITY] {
        assert!(!Input { x, ..Input::default() }.valid());
    }
    assert!(
        !Input {
            zoom: 2.0,
            ..Input::default()
        }
        .valid()
    );
}

#[test]
fn inputs_are_ordered_and_taps_are_consumed_exactly_once() {
    let bridge = Bridge::default();
    let lease = bridge.claim().unwrap();
    let t = Instant::now();
    bridge
        .current(lease.id, |guest| {
            guest.status.state = State::Playing;
            let start = Input {
                seq: 1,
                attack: true,
                x: 1.0,
                ..Input::default()
            };
            assert!(guest.accept(start, t));
            assert!(guest.accept(
                Input {
                    seq: 2,
                    y: 1.0,
                    ..Input::default()
                },
                t
            ));
            assert!(!guest.accept(start, t));
            let input = guest.poll(t);
            assert!(input.attack);
            assert_eq!((input.x, input.y), (0.0, 1.0));
            assert!(!guest.poll(t).attack);
            assert_eq!(guest.poll(t + STALE).direction(), [0., 0.]);
            assert!(guest.accept(
                Input {
                    seq: 3,
                    next: true,
                    ..start
                },
                t + STALE
            ));
            let late = guest.poll(t + STALE * 2);
            assert!(!late.next && !late.attack);
        })
        .unwrap();
}

#[test]
fn neutral_heartbeats_do_not_extend_a_tap_across_a_stall() {
    let b = Bridge::default();
    let lease = b.claim().unwrap();
    let t = Instant::now();
    b.current(lease.id, |guest| {
        guest.status.state = State::Playing;
        for seq in 1..=12 {
            let input = Input {
                seq,
                attack: seq == 1,
                ability: seq == 12,
                ..Input::default()
            };
            assert!(guest.accept(input, t + Duration::from_millis(u64::from(seq) * 100)));
        }
        let current = guest.poll(t + Duration::from_millis(1210));
        assert!(current.ability && !current.attack);
        guest.status.state = State::Paused;
        assert!(guest.accept(
            Input {
                seq: 13,
                next: true,
                x: 1.,
                ..Input::default()
            },
            t + STALE * 3
        ));
        let paused = guest.poll(t + STALE * 3);
        assert!(!paused.next);
        assert_eq!(paused.x, 0.);
    })
    .unwrap();
}

#[test]
fn movement_uses_the_guests_camera_and_normalizes_diagonals() {
    let mut input = Input {
        y: 1.,
        ..Input::default()
    };
    assert_eq!(input.direction(), [1., 0.]);
    input.yaw = std::f32::consts::FRAC_PI_2;
    let [x, y] = input.direction();
    assert!(x.abs() < 1e-5 && y > 0.99);
    input.x = 1.;
    let [x, y] = input.direction();
    assert!(x > 0.7 && y > 0.7 && x.hypot(y) <= 1.00001);
}

#[test]
fn reconnect_releases_ownership_and_discards_old_frames() {
    let b = Bridge::default();
    let first = b.claim().unwrap();
    assert!(b.claim().is_none());
    let old = first.id;
    b.status(
        old,
        Status {
            state: State::Playing,
            ..Status::default()
        },
    );
    b.frame(old, vec![1]);
    b.frame(old, vec![2]);
    assert_eq!(b.current(old, |g| g.jpeg.take().unwrap()[0]), Some(2));
    drop(first);
    assert!(b.input().is_none());
    let second = b.claim().unwrap();
    b.status(
        second.id,
        Status {
            state: State::Playing,
            ..Status::default()
        },
    );
    b.frame(old, vec![3]);
    assert!(b.current(second.id, |g| g.jpeg.is_none()).unwrap());
    b.frame(second.id, vec![4]);
    b.status(second.id, Status::default());
    assert!(b.current(second.id, |g| g.jpeg.is_none()).unwrap());
}
