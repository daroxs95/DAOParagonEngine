//! Download and open a checkpoint away from the render thread. Only the normal
//! loading mode can replace the title's world, and only its exact request can
//! turn the local input and simulation over to a multiplayer session.
use super::{Helper, LoadOutcome, LoadedGame, load_outcome};
use crate::coop::{Joining, Settings, controls, menus, replica, savegame, status};
use crate::save::profile::OwnProfile;
use bevy::prelude::*;
use paragon_coop::{Client, launch::Scratch};
use paragon_core::gui::Interface;
use std::path::PathBuf;

pub(super) struct Incoming {
    profile: Scratch,
    opened: LoadedGame,
    session: Joining,
}

impl Incoming {
    pub(super) fn receive(channel: &str) -> Result<Self, String> {
        let (client, epoch, data) = Client::join_lobby(channel).map_err(|e| e.to_string())?;
        let profile = Scratch::create().map_err(|e| e.to_string())?;
        let opened = crate::coop::open_checkpoint(profile.path(), &data, epoch)?;
        Ok(Self {
            profile,
            opened,
            session: Joining::new(client, epoch),
        })
    }

    pub(super) fn load(self, world: &mut World, helper: Helper) -> Result<(), String> {
        if world.contains_resource::<Profile>() || world.contains_resource::<Joining>() {
            return Err("Already joining a session".into());
        }
        let name = self.opened.name.clone();
        let mut settings = world.resource_mut::<Settings>();
        let original = settings.saves_dir.replace(self.profile.path().to_owned());
        let request = match savegame::loading::load_opened_tracked(world, self.opened) {
            Ok((id, _)) => id,
            Err(e) => {
                world.resource_mut::<Settings>().saves_dir = original;
                // A failed remote save must never retry as a slot in the player's own profile.
                world.resource_mut::<paragon_core::gui::Interface>().add_in_load.clear();
                return Err(e);
            }
        };
        world.insert_resource(Profile {
            original,
            achievements: OwnProfile::of(world.resource::<Interface>()),
            scratch: self.profile,
            _bridge: helper,
            pending: Some((request, name, self.session)),
        });
        crate::ui::saves::into_game(world);
        Ok(())
    }
}

#[derive(Resource)]
struct Profile {
    original: Option<PathBuf>,
    achievements: OwnProfile,
    scratch: Scratch,
    _bridge: Helper,
    pending: Option<(u64, String, Joining)>,
}

pub(in crate::coop) fn root(world: &World) -> Option<&std::path::Path> {
    world.get_resource::<Profile>().map(|profile| profile.scratch.path())
}

pub(in crate::coop) fn update(world: &mut World) {
    let Some(profile) = world.get_resource::<Profile>() else {
        return;
    };
    if let Some((request, name, _)) = &profile.pending {
        match load_outcome(world, *request, name) {
            Some(LoadOutcome::Queued | LoadOutcome::InProgress) => return,
            Some(LoadOutcome::Loaded) if world.get_resource::<LoadedGame>().is_some_and(|g| g.name == *name) => {
                let (_, _, session) = world.resource_mut::<Profile>().pending.take().unwrap();
                controls::activate(world, true);
                world.insert_resource(session);
                return;
            }
            _ => {
                eprintln!("Multiplayer: loading the host's session failed or was interrupted");
            }
        }
    } else if !crate::coop::returned_to_menu(world) {
        return;
    }
    restore(world);
}

pub(crate) fn restore(world: &mut World) {
    let Some(profile) = world.remove_resource::<Profile>() else {
        return;
    };
    crate::coop::scene::stop(world);
    world.remove_resource::<Joining>();
    world.remove_resource::<crate::coop::Leaving>();
    if world.contains_resource::<controls::GuestControls>() {
        menus::close(world);
        controls::deactivate(world);
        replica::reset(world);
    }
    status::show(world, "");
    world.resource_mut::<Settings>().saves_dir = profile.original;
    profile.achievements.apply(&mut world.resource_mut::<Interface>());
    crate::coop::caption(world, "Solo", "Session closed");
}
