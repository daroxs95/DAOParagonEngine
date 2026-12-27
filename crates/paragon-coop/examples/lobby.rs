//! Loopback integration fixture only. Shows a generated test pattern, never the desktop or a game.
use paragon_coop::{Host, State, Status};
use std::time::Duration;

fn main() -> std::io::Result<()> {
    let host = Host::start(
        std::env::var("PARAGON_COOP_TOKEN").expect("set PARAGON_COOP_TOKEN"),
        include_str!("../../paragon-engine/src/coop/guest.html"),
    )?;
    let bridge = host.bridge();
    println!("Local test lobby ready");
    let mut pixels = vec![0u8; 160 * 90 * 3];
    for (i, p) in pixels.chunks_exact_mut(3).enumerate() {
        p.copy_from_slice(&[(i % 160) as u8, 24 + (i / 160) as u8, 110]);
    }
    loop {
        if let Some((id, controls)) = bridge.input()
            && controls.seq != 0
        {
            bridge.status(
                id,
                Status {
                    state: State::Playing,
                    name: "Companion".into(),
                    health: 75,
                    ability: "Strike".into(),
                    message: String::new(),
                },
            );
            bridge.encode(id, 160, 90, &pixels).unwrap();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
