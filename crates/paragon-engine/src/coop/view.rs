//! A second view of the host's world, never a capture of the host's display.
//! Only the primary camera has PathCamera, GameFrameEffects, the HUD and a listener.

use std::sync::mpsc::SyncSender;
use std::time::Duration;

use bevy::camera::{CameraUpdateSystems, Exposure, Hdr, RenderTarget};
use bevy::prelude::*;
use bevy::render::gpu_readback::{ReadbackComplete, ReadbackOnce};
use bevy::render::render_resource::{TextureFormat, TextureUsages};
use bevy::render::view::{DebandDither, Tonemapping};
use paragon_core::camera::{AREA_NEAR, PULL_MASK, PULL_RADIUS};

use crate::coords::to_bevy;
use crate::movement::ground::Ground;

const WIDTH: u32 = 960;
const HEIGHT: u32 = 540;
const FRAME_INTERVAL: Duration = Duration::from_millis(50);
const READBACK_TIMEOUT: Duration = Duration::from_secs(1);

/// Updated by the host in Update. Coordinates are DAO's (+Z up), angles in radians.
#[derive(Resource, Clone, Copy, Debug)]
pub(super) struct GuestView {
    pub(super) session: u64,
    /// Feet of the assigned companion. None releases the camera and its render target.
    pub(super) focus: Option<[f32; 3]>,
    /// Forward heading from +X toward +Y, matching movement input.
    pub(super) yaw: f32,
    /// Depression below horizontal.
    pub(super) pitch: f32,
    pub(super) distance: f32,
}

impl Default for GuestView {
    fn default() -> Self {
        Self {
            session: 0,
            focus: None,
            yaw: 0.0,
            pitch: 0.6,
            distance: 6.0,
        }
    }
}

pub(super) struct Frame {
    pub(super) session: u64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rgb: Vec<u8>,
}

#[derive(Resource)]
struct FrameSink(SyncSender<Frame>);

#[derive(Component)]
struct GuestCamera {
    session: u64,
    image: Handle<Image>,
    next_frame: Duration,
}

#[derive(Component)]
struct Pending {
    session: u64,
    requested: Duration,
}

pub(super) fn install(app: &mut App, frames: SyncSender<Frame>) {
    app.init_resource::<GuestView>()
        .insert_resource(FrameSink(frames))
        .add_systems(
            PostUpdate,
            render.before(CameraUpdateSystems).before(TransformSystems::Propagate),
        );
}

fn pose(view: &GuestView, focus: Vec3, ground: Option<&Ground>) -> Transform {
    let pivot = focus + 1.35 * Vec3::Z;
    let (sin, cos) = view.yaw.sin_cos();
    let (down, horizontal) = view.pitch.clamp(0.05, 1.35).sin_cos();
    let back = Vec3::new(-cos * horizontal, -sin * horizontal, down);
    let mut distance = view.distance.clamp(3.0, 14.0);
    // Use the explore camera's capsule and collision mask to pull in at walls.
    if let Some(hit) = ground.and_then(|scene| {
        scene.camera_sweep(
            pivot.to_array(),
            (pivot + distance * back).to_array(),
            PULL_RADIUS,
            PULL_MASK,
        )
    }) {
        distance = (Vec3::from_array(hit) - pivot).dot(back).clamp(PULL_RADIUS, distance);
    }
    Transform::from_translation(to_bevy(pivot + distance * back)).looking_to(to_bevy(-back), Vec3::Y)
}

fn render(
    mut commands: Commands,
    time: Res<Time<Real>>,
    view: Res<GuestView>,
    ground: Option<Res<Ground>>,
    mut images: ResMut<Assets<Image>>,
    mut cameras: Query<(Entity, &mut GuestCamera, &mut Transform)>,
    requests: Query<(Entity, &Pending)>,
) {
    let now = time.elapsed();
    let focus = view
        .focus
        .map(Vec3::from_array)
        .filter(|p| p.is_finite() && view.yaw.is_finite() && view.pitch.is_finite() && view.distance.is_finite());
    // One GPU transfer at a time. Dropping its observer on disconnect prevents late
    // pixels from reaching another session. A missing GPU asset can skip a readback.
    let mut waiting = false;
    for (entity, request) in &requests {
        if focus.is_none()
            || request.session != view.session
            || now.saturating_sub(request.requested) >= READBACK_TIMEOUT
        {
            commands.entity(entity).try_despawn();
        } else {
            waiting = true;
        }
    }

    if let Ok((entity, mut state, mut at)) = cameras.single_mut() {
        if let Some(focus) = focus
            && state.session == view.session
        {
            // The character pass retains meshes for each active view and updates them by
            // visibility deltas. Toggling the camera can discard the party between captures.
            *at = pose(&view, focus, ground.as_deref());
            if !waiting && now >= state.next_frame {
                state.next_frame = now + FRAME_INTERVAL;
                commands
                    .spawn((
                        Pending {
                            session: view.session,
                            requested: now,
                        },
                        ReadbackOnce::texture(state.image.clone()),
                    ))
                    .observe(deliver);
            }
            return;
        }
        commands.entity(entity).despawn();
    }

    let Some(focus) = focus else { return };
    let mut image = Image::new_target_texture(WIDTH, HEIGHT, TextureFormat::Rgba8UnormSrgb, None);
    image.texture_descriptor.usage |= TextureUsages::COPY_SRC;
    let image = images.add(image);
    // Let Bevy allocate the image and prepare the view before the first readback.
    commands.spawn((
        GuestCamera {
            session: view.session,
            image: image.clone(),
            next_frame: now + FRAME_INTERVAL,
        },
        Camera3d::default(),
        Camera { order: -1, ..default() },
        RenderTarget::Image(image.into()),
        Hdr,
        Exposure {
            ev100: (1.0f32 / 1.2).log2(),
        },
        Tonemapping::SomewhatBoringDisplayTransform,
        DebandDither::Enabled,
        Msaa::Off,
        Projection::Perspective(PerspectiveProjection {
            fov: 60.0_f32.to_radians(),
            near: AREA_NEAR,
            far: crate::camera::projection::AREA_FAR,
            ..default()
        }),
        pose(&view, focus, ground.as_deref()),
    ));
}

fn deliver(
    event: On<ReadbackComplete>,
    mut commands: Commands,
    requests: Query<&Pending>,
    view: Res<GuestView>,
    sink: Res<FrameSink>,
) {
    let Ok(request) = requests.get(event.entity) else {
        return;
    };
    commands.entity(event.entity).try_despawn();
    if view.focus.is_none() || view.session != request.session {
        return;
    }
    // Each RGBA row is 3840 bytes, exactly 15 GPU copy alignments. No padding or swizzle.
    const { assert!((WIDTH * 4).is_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)) };
    if event.data.len() != (WIDTH * HEIGHT * 4) as usize {
        return;
    }
    let mut rgb = Vec::with_capacity((WIDTH * HEIGHT * 3) as usize);
    for pixel in event.data.chunks_exact(4) {
        rgb.extend_from_slice(&pixel[..3]);
    }
    // Never block the simulation on encoding or a slow connection.
    let _ = sink.0.try_send(Frame {
        session: request.session,
        width: WIDTH,
        height: HEIGHT,
        rgb,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::render_path::PathCamera;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn orbit_follows_game_heading_and_stays_above_the_companion() {
        let focus = Vec3::new(8.0, 2.0, 4.0);
        let pivot = to_bevy(focus + Vec3::Z * 1.35);
        for (yaw, forward) in [(0.0, Vec3::X), (std::f32::consts::FRAC_PI_2, Vec3::NEG_Z)] {
            let view = GuestView { yaw, ..default() };
            let at = pose(&view, focus, None);
            let to_pivot = pivot - at.translation;
            assert!((to_pivot.length() - view.distance).abs() < 1e-4);
            assert!(at.translation.y > pivot.y);
            assert!(at.forward().dot(to_pivot.normalize()) > 0.999);
            assert!(to_pivot.with_y(0.0).normalize().dot(forward) > 0.999);
        }
    }

    #[test]
    fn captures_only_the_guest_image_and_releases_it_on_disconnect() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>().init_resource::<Assets<Image>>();
        let (tx, rx) = sync_channel(1);
        install(&mut app, tx);
        let primary = app.world_mut().spawn((Camera3d::default(), PathCamera)).id();
        app.update();
        let mut cameras = app.world_mut().query_filtered::<Entity, With<GuestCamera>>();
        let mut requests = app.world_mut().query_filtered::<Entity, With<Pending>>();
        assert_eq!(cameras.iter(app.world()).count(), 0);
        app.world_mut().resource_mut::<GuestView>().focus = Some([0.0; 3]);
        app.update();
        let guest = cameras.single(app.world()).unwrap();
        assert_ne!(guest, primary);
        assert!(app.world().get::<PathCamera>(guest).is_none());
        assert!(matches!(
            app.world().get::<RenderTarget>(guest),
            Some(RenderTarget::Image(_))
        ));
        assert_eq!(requests.iter(app.world()).count(), 0);
        app.world_mut().resource_mut::<Time<Real>>().advance_by(FRAME_INTERVAL);
        app.update();
        let request = requests.single(app.world()).unwrap();
        let mut data = vec![0; (WIDTH * HEIGHT * 4) as usize];
        data[..8].copy_from_slice(&[11, 12, 13, 14, 21, 22, 23, 24]);
        app.world_mut().trigger(ReadbackComplete { entity: request, data });
        let frame = rx.try_recv().unwrap();
        assert_eq!(&frame.rgb[..6], &[11, 12, 13, 21, 22, 23]);
        assert_eq!(frame.rgb.len(), (WIDTH * HEIGHT * 3) as usize);
        app.update();
        assert!(app.world().get::<Camera>(guest).unwrap().is_active);
        assert_eq!(requests.iter(app.world()).count(), 0);
        app.world_mut().resource_mut::<Time<Real>>().advance_by(FRAME_INTERVAL);
        app.update();
        let pending = requests.single(app.world()).unwrap();
        app.world_mut().resource_mut::<GuestView>().focus = None;
        app.update();
        assert!(app.world().get_entity(guest).is_err());
        assert!(app.world().get_entity(pending).is_err());
        assert!(app.world().get::<Camera>(primary).unwrap().is_active);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn slow_readback_cannot_accumulate_or_cross_sessions() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>().init_resource::<Assets<Image>>();
        let (tx, rx) = sync_channel(1);
        install(&mut app, tx);
        app.world_mut().resource_mut::<GuestView>().focus = Some([0.0; 3]);
        app.update();
        let mut requests = app.world_mut().query_filtered::<Entity, With<Pending>>();
        let tick = |app: &mut App| {
            app.world_mut().resource_mut::<Time<Real>>().advance_by(FRAME_INTERVAL);
            app.update();
        };
        tick(&mut app);
        let first = requests.single(app.world()).unwrap();
        tick(&mut app);
        assert_eq!(requests.single(app.world()).unwrap(), first);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(READBACK_TIMEOUT);
        app.update();
        let retry = requests.single(app.world()).unwrap();
        assert_ne!(retry, first);
        app.world_mut().resource_mut::<GuestView>().session += 1;
        app.world_mut().trigger(ReadbackComplete {
            entity: retry,
            data: vec![0; (WIDTH * HEIGHT * 4) as usize],
        });
        assert!(rx.try_recv().is_err());
        app.update();
        assert_eq!(requests.iter(app.world()).count(), 0);
    }
}
