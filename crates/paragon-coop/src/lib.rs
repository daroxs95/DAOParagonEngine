//! A single guest can send only companion controls. The game loop never waits for a network round trip.

mod server;

use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use server::{Host, PORT};

/// No entity IDs, file paths, commands or scripts are accepted from the guest.
#[derive(Debug, Copy, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub seq: u32,
    pub x: f32,
    pub y: f32,
    pub yaw: f32,
    pub zoom: f32,
    pub attack: bool,
    pub next: bool,
    pub ability: bool,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            seq: 0,
            x: 0.0,
            y: 0.0,
            yaw: 0.0,
            zoom: 7.0,
            attack: false,
            next: false,
            ability: false,
        }
    }
}

impl Input {
    fn valid(self) -> bool {
        self.x.abs() <= 1.0 && self.y.abs() <= 1.0 && self.yaw.abs() <= 1000.0 && (3.0..=14.0).contains(&self.zoom)
    }

    /// Camera-relative stick to the game's right-handed horizontal XY plane.
    pub fn direction(self) -> [f32; 2] {
        let length = self.x.hypot(self.y).max(1.0);
        let (sin, cos) = self.yaw.sin_cos();
        [
            (cos * self.y + sin * self.x) / length,
            (sin * self.y - cos * self.x) / length,
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Waiting,
    Playing,
    Paused,
}

#[derive(Clone, Default, Serialize)]
pub struct Status {
    pub state: State,
    pub name: String,
    pub health: u8,
    pub ability: String,
    pub message: String,
}

struct Guest {
    id: u64,
    last_input: Instant,
    input: Input,
    taps: [Option<Instant>; 3],
    status: Status,
    jpeg: Option<Bytes>,
}

impl Guest {
    fn accept(&mut self, input: Input, now: Instant) -> bool {
        if !input.valid() || input.seq <= self.input.seq {
            return false;
        }
        // A heartbeat refreshes only the axes. Never replay a tap across a long game stall.
        if self.status.state == State::Playing {
            for (at, pressed) in self.taps.iter_mut().zip([input.next, input.attack, input.ability]) {
                if pressed {
                    *at = Some(now);
                }
            }
        }
        self.last_input = now;
        self.input = input;
        true
    }

    fn poll(&mut self, now: Instant) -> Input {
        let mut input = self.input;
        [input.next, input.attack, input.ability] =
            std::mem::take(&mut self.taps).map(|at| at.is_some_and(|t| now.duration_since(t) < STALE));
        if self.status.state != State::Playing || now.duration_since(self.last_input) >= STALE {
            input = Input {
                seq: input.seq,
                yaw: input.yaw,
                zoom: input.zoom,
                ..Input::default()
            };
        }
        input
    }
}

const STALE: Duration = Duration::from_millis(450);

#[derive(Default)]
struct Slot {
    generation: u64,
    active: Option<Guest>,
}

/// Shared by the simulation and the encoder. A single replaceable frame bounds memory on slow links.
#[derive(Clone, Default)]
pub struct Bridge(Arc<Mutex<Slot>>);

impl Bridge {
    fn claim(&self) -> Option<Lease> {
        let mut slot = self.0.lock().ok()?;
        if slot.active.is_some() {
            return None;
        }
        slot.generation = slot.generation.checked_add(1)?;
        let id = slot.generation;
        slot.active = Some(Guest {
            id,
            last_input: Instant::now(),
            input: Input::default(),
            taps: [None; 3],
            status: Status::default(),
            jpeg: None,
        });
        Some(Lease {
            id,
            bridge: self.clone(),
        })
    }

    fn current<T>(&self, id: u64, f: impl FnOnce(&mut Guest) -> T) -> Option<T> {
        let mut slot = self.0.lock().ok()?;
        slot.active.as_mut().filter(|g| g.id == id).map(f)
    }

    pub fn input(&self) -> Option<(u64, Input)> {
        let mut slot = self.0.lock().ok()?;
        let guest = slot.active.as_mut()?;
        Some((guest.id, guest.poll(Instant::now())))
    }

    pub fn status(&self, id: u64, status: Status) {
        self.current(id, |g| {
            if status.state != State::Playing {
                g.taps = [None; 3];
            }
            if status.state == State::Waiting {
                g.jpeg = None;
            }
            g.status = status;
        });
    }

    /// Call on the encoding worker, never the main/render thread.
    pub fn encode(&self, id: u64, width: u32, height: u32, rgb: &[u8]) -> image::ImageResult<()> {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 72).encode(
            rgb,
            width,
            height,
            image::ExtendedColorType::Rgb8,
        )?;
        self.frame(id, jpeg);
        Ok(())
    }

    fn frame(&self, id: u64, jpeg: Vec<u8>) {
        self.current(id, |g| {
            if g.status.state != State::Waiting {
                g.jpeg = Some(jpeg.into());
            }
        });
    }
}

/// Releasing the socket on disconnect, failure, timeout or runtime shutdown releases the actor.
struct Lease {
    id: u64,
    bridge: Bridge,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.bridge.0.lock()
            && slot.active.as_ref().is_some_and(|g| g.id == self.id)
        {
            slot.active = None;
        }
    }
}

#[cfg(test)]
mod tests;
