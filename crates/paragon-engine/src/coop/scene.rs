//! Durable presentation events. The network identifies a native ShowLine or PlayCutscene,
//! never a camera image, a pose stream, a dialogue choice to execute, or a script.
use super::{party, replica};
use crate::{
    conversation::{
        cutscene::{self, Cutscenes},
        dialogue::{Dialogue, lines},
    },
    scripting::rules,
    world::level::{Install, ShownArea},
};
use bevy::prelude::*;
use paragon_coop::{GuestUpdate, Scene, SceneCut};
use paragon_core::{
    conversation::{dialogue_mode::LinePresentation, participants, scene_objects, walk::conversation_end_look_ats},
    game::party::selection,
    gui::GameMode,
    scripting::value::OBJECT_INVALID,
};

#[derive(Default)]
pub(super) struct Director {
    serial: u64,
    last: Option<(Option<LinePresentation>, Scene)>,
    clock: i64,
}

fn object(id: u32) -> Option<u32> {
    (id != 0 && id != OBJECT_INVALID).then_some(id)
}

impl Director {
    pub(super) fn capture(
        &mut self,
        world: &World,
        area: Option<u32>,
        generation: Option<u32>,
    ) -> Option<(Scene, i64)> {
        let current = (!party::loading(world)
            && area.is_some()
            && world.get_resource::<ShownArea>().and_then(|a| a.0) == area
            && generation == Some(world.get_resource::<rules::RulesReplaced>().map_or(0, |r| r.0)))
        .then(|| active(world))
        .flatten();
        let Some((line, mut scene, clock)) = current else {
            self.last = None;
            return None;
        };
        // A late join gets exactly the same event and its current playback time.
        scene.serial = self.serial;
        if self
            .last
            .as_ref()
            .is_none_or(|(key, prev)| *key != line || *prev != scene)
            || clock < self.clock
        {
            self.serial = self.serial.wrapping_add(1).max(1);
            scene.serial = self.serial;
            self.last = Some((line, scene.clone()));
        }
        self.clock = clock;
        scene.valid().then_some((scene, clock))
    }
}

fn active(world: &World) -> Option<(Option<LinePresentation>, Scene, i64)> {
    let w = rules::rules(world);
    let cut = world.get_resource::<Cutscenes>()?.playing.as_ref();
    let mut scene = Scene::default();
    let mut key = None;
    match w.game_mode_controller().mode() {
        GameMode::Dialog => {
            let d = world.get_resource::<Dialogue>()?;
            let c = d.mode.conversation()?;
            scene.file = c.file().name.strip_suffix(".dlg").unwrap_or(&c.file().name).to_owned();
            scene.line = Some(d.mode.shown_line()?);
            scene.speaker = d.speaker().and_then(object);
            scene.owner = object(c.owner());
            scene.other = object(c.other());
            scene.partner = object(paragon_core::game_modes::staging::partner_is(
                selection::controlled(w.party_state()),
                c.owner(),
                w.hero(),
                OBJECT_INVALID,
            ));
            scene.slideshow = d.mode.slideshow();
            key = d.mode.presentation();
        }
        GameMode::Cutscene => {
            let name = &cut?.name;
            scene.file = name.strip_suffix(".cut").unwrap_or(name).to_owned();
        }
        _ => return None,
    }
    let clock = if let Some(cut) = cut {
        scene.cut = Some(cut.scene_event());
        (cut.player.time() * 1000.).round().clamp(0., 86_400_000.) as i64
    } else {
        0
    };
    replica::identify_cast(world, &mut scene);
    Some((key, scene, clock))
}

/// Exists only while the normal conversation and cutscene presenters follow a host event.
#[derive(Resource, Default)]
pub(crate) struct Playback {
    serial: u64,
    pub(crate) partner: Option<u32>,
    pub(crate) cut: Option<SceneCut>,
    pub(crate) seconds: f32,
    pub(crate) script_cut: bool,
    file: Option<std::sync::Arc<paragon_core::conversation::file::ConversationFile>>,
    previous_fade: Option<(u32, f32)>,
}

impl Playback {
    /// Camera and rendering use the host's shot mode without running its game-mode scripts.
    pub(crate) fn mode(&self) -> GameMode {
        if self.script_cut {
            GameMode::Cutscene
        } else {
            GameMode::Dialog
        }
    }
}

pub(super) fn receive(world: &mut World, update: &GuestUpdate) {
    // A jitter gap is not a stop event. The checkpoint or the next world record
    // owns the transition, even if a menu has hidden the dialogue movie.
    if matches!(update, GuestUpdate::Loading) {
        return;
    }
    let state = match update {
        GuestUpdate::World(state) => state.scene.as_ref().map(|s| (s, state.world_ms)),
        _ => None,
    };
    let Some((scene, ms)) = state else {
        stop(world);
        return;
    };
    if !super::in_play(world) {
        return;
    }
    let seconds = ms as f32 * 0.001;
    if let Some(mut playing) = world.get_resource_mut::<Playback>()
        && playing.serial == scene.serial
    {
        playing.seconds = seconds;
        return;
    }
    let cast = replica::map_cast(world, scene);
    let local = |id| cast.get(&id).copied().or_else(|| replica::local_id(world, id));
    let map = |id: Option<u32>| id.and_then(local).unwrap_or(OBJECT_INVALID);
    let (owner, other, speaker) = (map(scene.owner), map(scene.other), map(scene.speaker));
    if scene.speaker.is_some() && speaker == OBJECT_INVALID && scene.cut.is_none() && !scene.slideshow {
        // A guest may still be attaching drawings after a checkpoint. Do not
        // consume the serial or tell the camera to track an invalid object.
        stop(world);
        return;
    }
    let mut cut = scene.cut.clone();
    if let Some(cut) = &mut cut {
        cut.cast.retain_mut(|(_, id)| {
            if let Some(mapped) = local(*id) {
                *id = mapped;
                true
            } else {
                false
            }
        });
    }
    let partner = scene.partner.and_then(local);
    // Let Follow::queue tear down the previous shot and transfer participants,
    // camera offset and look-at state just as it does for a local line change.
    let file = world
        .get_resource::<Playback>()
        .and_then(|p| p.file.clone())
        .filter(|file| {
            scene.line.is_some()
                && scene.file == file.name
                && world
                    .resource::<Dialogue>()
                    .mode
                    .conversation()
                    .is_some_and(|c| c.owner() == owner && c.other() == other)
        });
    if file.is_some() {
        finish_media(world);
    } else if world.contains_resource::<Playback>() {
        release(world);
    } else {
        replica::begin_scene(world);
        rules::rules_mut(world).tell(paragon_core::game_modes::roof_fade::ShowRoofsForScene { restore: false });
    }
    let playback = Playback {
        serial: scene.serial,
        file: None,
        partner,
        cut,
        seconds,
        script_cut: scene.line.is_none(),
        previous_fade: partner
            .filter(|&p| scene.cut.is_none() && !scene.slideshow && p != speaker)
            .map(|p| {
                (
                    p,
                    paragon_core::world::objects::scene::scene_alpha(rules::rules(world), p),
                )
            }),
    };
    world.insert_resource(playback);
    crate::modes::sync_scene_mode(world);
    let Some(line) = scene.line else {
        *rules::rules_mut(world)
            .conversation_state_mut()
            .cutscene_mode
            .subtitle_mut() = default();
        cutscene::loading::present_cut(world, &scene.file);
        return;
    };
    let Some(install) = Install::of(world) else { return };
    let Some(file) = file.or_else(|| paragon_data::conversations::read(&install, &scene.file).ok()) else {
        warn!("Missing installed conversation {}", scene.file);
        return;
    };
    world.resource_mut::<Playback>().file = Some(file.clone());
    let mut dialogue = world.resource_mut::<Dialogue>();
    if !dialogue
        .mode
        .present_line(file, owner, other, speaker, line, scene.serial, scene.slideshow)
    {
        warn!("Missing line {line} of {}", scene.file);
        return;
    }
    if scene.cut.is_none() {
        dialogue.mode.present_without_cut();
    }
    dialogue.follow_source(&install);
    if let Some((id, _)) = world.resource::<Playback>().previous_fade {
        paragon_core::world::objects::scene::set_fade(rules::rules_mut(world), id, 0.);
    }
}

/// Bind, draw and release through the ordinary scene code. No quest callbacks,
/// module events or end scripts can be run by this presentation host.
pub(crate) struct Presentation;
impl paragon_core::conversation::Scripts for Presentation {
    fn run(&mut self, _: &mut paragon_core::world::World, _: &str, _: u32) -> Result<Option<i32>, String> {
        Ok(None)
    }
    fn deliver_now(
        &mut self,
        _: &mut paragon_core::world::World,
        _: u32,
        _: paragon_core::scripting::events::EventData,
    ) {
    }
    fn with_game(&mut self, w: &mut paragon_core::world::World, f: &mut dyn FnMut(&mut paragon_core::game::Game<'_>)) {
        w.with_installed_tables(f);
    }
    fn release_look_at(&mut self, w: &mut paragon_core::world::World, id: u32) -> Option<scene_objects::ReleaseShown> {
        w.with_installed_tables(|game| scene_objects::release_look_at(game, id, None))
    }
}

fn finish_media(world: &mut World) {
    let playback = world.resource::<Playback>();
    if let Some((id, alpha)) = playback.previous_fade {
        paragon_core::world::objects::scene::set_fade(rules::rules_mut(world), id, alpha);
    }
    if let Some(playing) = world.resource_mut::<Cutscenes>().playing.as_mut()
        && !playing.player.is_finished(true)
    {
        playing.player.mark_skipped_to_end();
    }
    lines::stop_remote_line(world);
}

fn release(world: &mut World) {
    if !rules::has_rules(world) {
        world.remove_resource::<Playback>();
        return;
    }
    finish_media(world);
    let playback = world.remove_resource::<Playback>().unwrap();
    if playback.script_cut {
        cutscene::loading::release_presented_cut(world);
        *rules::rules_mut(world)
            .conversation_state_mut()
            .cutscene_mode
            .subtitle_mut() = default();
    } else {
        cutscene::loading::let_go_line_with_conversation(world);
        let mut d = std::mem::take(&mut *world.resource_mut::<Dialogue>());
        if let Some(list) = d.participants_mut() {
            let w = rules::rules_mut(world);
            participants::release_effects(w, &mut Presentation, &list.release_all(false));
            let ids = list.ids();
            conversation_end_look_ats(w, &ids);
            participants::erase(w, &ids);
        }
    }
    world.insert_resource(cutscene::FollowedLine::default());
}

pub(super) fn stop(world: &mut World) {
    if world.contains_resource::<Playback>() {
        release(world);
        if rules::has_rules(world) {
            rules::rules_mut(world).tell(paragon_core::game_modes::roof_fade::ShowRoofsForScene { restore: true });
        }
        replica::end_scene(world);
        crate::modes::sync_scene_mode(world);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paragon_core::{
        conversation::{
            cutscene::cutscene_player::{CutHeader, CutscenePlayer, Holder},
            file::{ConversationFile, FileLine},
        },
        world::{World as Rules, state::object::ObjectType},
    };
    use std::sync::Arc;

    #[test]
    fn one_show_line_survives_republication_but_a_new_visit_restarts_the_same_line() {
        let mut game = Rules::default();
        let area = game.add(ObjectType::Area, "a", "a", game.module(), default());
        let owner = game.add(ObjectType::Creature, "guard", "guard", area, default());
        let hero = game.hero();
        game.put_in_area(hero, area);
        game.game_mode_controller_mut().set_mode_for_test(GameMode::Dialog);
        let file = Arc::new(ConversationFile {
            name: "guard.dlg".into(),
            lines: vec![Some(FileLine::default())],
            ..default()
        });
        let mut dialogue = Dialogue::default();
        assert!(
            dialogue
                .mode
                .present_line(file.clone(), owner, hero, owner, 0, 1, false)
        );
        let world = game.ecs_mut();
        world.insert_resource(dialogue);
        world.insert_resource(ShownArea(Some(area)));
        world.init_resource::<Cutscenes>();
        let mut director = Director::default();
        let first = director.capture(world, Some(area), Some(0)).unwrap();
        assert_eq!(first.0.file, "guard");
        assert_eq!(director.capture(world, Some(area), Some(0)).unwrap(), first);
        assert!(
            world
                .resource_mut::<Dialogue>()
                .mode
                .present_line(file, owner, hero, owner, 0, 2, false)
        );
        let next = director.capture(world, Some(area), Some(0)).unwrap();
        assert!(next.0.serial > first.0.serial);
        assert!(director.capture(world, Some(area), Some(1)).is_none());
    }

    #[test]
    fn native_seek_catches_up_to_a_skip_without_rewinding_on_old_samples() {
        let mut game = Rules::default();
        let mut player = CutscenePlayer::new(
            "guard".into(),
            CutHeader {
                fps: 10,
                run_time: 10.,
                ..default()
            },
            Holder::Script,
            (paragon_core::math::Vec3::ZERO, paragon_core::math::Quat::IDENTITY),
            vec![],
        );
        player.start();
        player.update(0., &mut game);
        player.sync_playhead(4.);
        player.update(0., &mut game);
        assert_eq!(player.time(), 4.);
        player.sync_playhead(1.);
        player.update(0.1, &mut game);
        assert!(player.time() > 4.);
    }
}
