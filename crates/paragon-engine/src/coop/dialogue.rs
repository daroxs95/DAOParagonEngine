//! Mirror the host's current NPC line through the guest's own conversation movie.
//! Only the host's dialogue mode runs scripts, evaluates replies or changes the plot.

use super::party;
use crate::{
    conversation::{
        cutscene::Cutscenes,
        dialogue::{Dialogue, DialogueInput, talks::Talks},
    },
    scripting::rules,
};
use bevy::prelude::*;
use paragon_coop::{DialogueView, GuestUpdate, Input, Snapshot};
use paragon_core::{
    conversation::dialogue_mode::LinePresentation,
    game::carry_out::GuestConversation,
    gui::{
        GameMode, ModeData,
        tree::{ConversationView, Hud, Tree},
    },
};

#[derive(Default)]
pub(super) struct HostDialogue {
    request: Option<GuestConversation>,
    /// Slots are presentation only. A replacement player never inherits an old seat's vote.
    peers: [Option<u64>; 3],
    presentation: Option<LinePresentation>,
    generation: u32,
    view: Option<DialogueView>,
}

fn text(mut s: String) -> String {
    // A movie token may contain localized line breaks. Never cut a multibyte character.
    s.truncate(s.floor_char_boundary(DialogueView::MAX_TEXT));
    s.replace(char::is_control, " ")
}

impl HostDialogue {
    pub(super) fn update(&mut self, world: &mut World, inputs: &[(u64, Input)], host: &paragon_coop::Host) {
        self.update_players(world, inputs, |peer| host.player_number(peer));
    }

    fn number(&self, peer: u64) -> Option<u8> {
        self.peers.iter().position(|&id| id == Some(peer)).map(|i| i as u8 + 2)
    }

    fn update_players(&mut self, world: &mut World, inputs: &[(u64, Input)], number: impl Fn(u64) -> Option<u8>) {
        let mut peers = [None; 3];
        for &(peer, _) in inputs {
            if let Some(slot @ 2..=4) = number(peer) {
                peers[usize::from(slot - 2)] = Some(peer);
            }
        }
        if let Some(view) = &mut self.view {
            for (i, &id) in peers.iter().enumerate() {
                if self.peers[i] != id {
                    view.votes[i + 1] = None;
                }
            }
        }
        self.peers = peers;
        if let Some(request) = world.remove_resource::<GuestConversation>() {
            self.request = Some(request);
        }
        if self.request.as_ref().is_some_and(|r| self.number(r.1).is_none()) {
            self.request = None;
        }
        let Some((presentation, mut view)) = self.capture(world) else {
            self.view = None;
            self.presentation = None;
            // The mode can take the request before the first line is shown, or
            // temporarily hide the current line during a cut. Keep that speaker.
            if let Some(GuestConversation(request, _)) = &self.request
                && !world.get_resource::<Dialogue>().is_some_and(|d| self.guest_owns(d))
                && (!rules::has_rules(world)
                    || !rules::rules(world)
                        .game_mode_controller()
                        .requests()
                        .iter()
                        .any(|r| matches!(&r.data, Some(ModeData::Conversation(c)) if c == request)))
            {
                self.request = None;
            }
            return;
        };
        // A second visit to the same conversation node is still a new prompt.
        // Changes to the visible reply list invalidate clicks on the previous list.
        if self.presentation != Some(presentation) || self.view.as_ref() != Some(&view) {
            self.generation = self.generation.wrapping_add(1).max(1);
            view.generation = self.generation;
            view.votes = [None; 4];
            self.presentation = Some(presentation);
            self.view = Some(view);
        }
        for &(peer, input) in inputs {
            let Some(slot) = self.number(peer) else { continue };
            let Some((generation, choice)) = input.reply else {
                continue;
            };
            let Some(view) = self.view.as_mut().filter(|v| v.generation == generation) else {
                continue;
            };
            if view.speaker != slot {
                if view.visible(choice) {
                    view.votes[usize::from(slot - 1)] = Some(choice);
                }
            } else if (choice == 0 || view.visible(choice))
                && let Some(mut pending) = world.get_resource_mut::<DialogueInput>()
                && pending.0.is_none()
            {
                // The native handler retains its lockout, cutscene and continue checks.
                pending.0 = Some(usize::from(choice));
            }
        }
    }

    fn guest_owns(&self, dialogue: &Dialogue) -> bool {
        !dialogue.mode.slideshow()
            && dialogue.mode.replies().len() <= usize::from(DialogueView::MAX_REPLIES)
            && self
                .request
                .as_ref()
                .zip(dialogue.mode.conversation())
                .is_some_and(|(GuestConversation(r, _), c)| {
                    !r.forced
                        && r.owner == c.owner()
                        && r.other == c.other()
                        && r.file
                            .strip_suffix(".dlg")
                            .unwrap_or(&r.file)
                            .eq_ignore_ascii_case(&c.file().name)
                })
    }

    fn listen(&mut self, dialogue: &Dialogue, choice: usize, connected: bool) -> bool {
        if !connected || !self.guest_owns(dialogue) {
            return false;
        }
        // Block the host's local skips and choices even during the first frame of a
        // new line, before it has a published prompt. Never vote on a previous line.
        if self.presentation == dialogue.mode.presentation()
            && let Some(view) = self.view.as_mut()
        {
            if view.speaker == 1 {
                return false;
            }
            if let Ok(n) = u8::try_from(choice)
                && view.visible(n)
                && view.replies.len() == dialogue.mode.replies().len()
            {
                view.votes[0] = Some(n);
            }
        }
        true
    }

    fn capture(&self, world: &World) -> Option<(LinePresentation, DialogueView)> {
        if party::loading(world) || rules::rules(world).game_mode_controller().mode() != GameMode::Dialog {
            return None;
        }
        let dialogue = world.get_resource::<Dialogue>()?;
        let presentation = dialogue.mode.presentation()?;
        let talks = world.get_resource::<Talks>()?;
        let runs_on = world
            .get_resource::<Cutscenes>()
            .and_then(|cuts| cuts.playing.as_ref())
            .is_some_and(crate::conversation::cutscene::Playing::runs_on_past_voice);
        let shown = dialogue.shown(talks, runs_on, 0.)?;
        let speaker = self
            .request
            .as_ref()
            .filter(|_| self.guest_owns(dialogue) && shown.responses.len() == dialogue.mode.replies().len())
            .and_then(|r| self.number(r.1))
            .unwrap_or(1);
        Some((
            presentation,
            DialogueView {
                generation: self.generation,
                speaker,
                viewer: 1,
                guest_turn: false,
                votes: self.view.as_ref().map_or([None; 4], |v| v.votes),
                line: text(shown.line),
                replies: shown
                    .responses
                    .into_iter()
                    .take(usize::from(DialogueView::MAX_REPLIES))
                    .map(|(line, _)| text(line))
                    .collect(),
            },
        ))
    }

    pub(super) fn publish(&self, state: &mut Snapshot, peer: u64) {
        if let (Some(mut view), Some(slot)) = (self.view.clone(), self.number(peer)) {
            view.viewer = slot;
            view.guest_turn = slot == view.speaker;
            state.message = if view.guest_turn {
                "Choose a reply  ·  Space to advance".into()
            } else {
                format!("Player {} chooses  ·  Select a reply to suggest it", view.speaker)
            };
            state.dialogue = Some(view);
        }
    }
}

/// Intercept only local input. The guest's validated response uses DialogueInput
/// directly. Losing the seat restores the host's controls without an extra step.
pub(crate) fn host_action(host: &mut super::Hosting, dialogue: &Dialogue, choice: usize) -> bool {
    let connected = host
        .dialogue
        .request
        .as_ref()
        .is_some_and(|r| host.host.player_number(r.1).is_some());
    host.dialogue.listen(dialogue, choice, connected)
}

#[derive(Resource)]
pub(super) struct GuestDialogue {
    view: DialogueView,
    choice: Option<u8>,
}

impl GuestDialogue {
    fn choose(&mut self, choice: u8) {
        if self.view.accepts((self.view.generation, choice)) {
            self.choice = Some(choice);
        }
    }

    pub(super) fn keys(&mut self, keys: &ButtonInput<KeyCode>) {
        use KeyCode::*;
        let digits = [
            Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9, Digit0,
        ];
        if let Some(i) = digits.iter().position(|&k| keys.just_pressed(k)) {
            self.choose(i as u8 + 1);
        } else if keys.just_pressed(Space) {
            self.choose(0);
        }
    }
}

/// Both direct and posted movie callbacks use this path. Never deliver them to
/// the local campaign, including a late callback after the last line disappeared.
pub(super) fn consume(world: &mut World, name: &str, args: &str) -> bool {
    let choice = match name {
        "Conversation.SelectResponse" => args.trim().parse::<u8>().ok().and_then(|i| i.checked_add(1)),
        "GameModeController.SkipDialogMessage" => Some(0),
        _ => return false,
    };
    if let Some(choice) = choice
        && let Some(mut guest) = world.get_resource_mut::<GuestDialogue>()
    {
        guest.choose(choice);
    }
    true
}

pub(super) fn receive(world: &mut World, update: &GuestUpdate) -> Option<Input> {
    let view = match update {
        GuestUpdate::World(state) => state.dialogue.as_ref(),
        _ => None,
    };
    let Some(view) = view.filter(|_| super::in_play(world) && !super::menus::open(world)) else {
        world.remove_resource::<GuestDialogue>();
        return None;
    };
    if let Some(mut guest) = world.get_resource_mut::<GuestDialogue>()
        && guest.view.generation == view.generation
        && guest.view.speaker == view.speaker
        && guest.view.viewer == view.viewer
        && guest.view.replies == view.replies
    {
        // A new suggestion does not supersede a choice already clicked by the speaker.
        guest.view.votes = view.votes;
        return guest.choice.take().map(|choice| Input {
            reply: Some((view.generation, choice)),
            ..default()
        });
    }
    world.insert_resource(GuestDialogue {
        view: view.clone(),
        choice: None,
    });
    None
}

fn annotate(line: &mut ConversationView, view: &DialogueView) {
    if !view.replies.iter().any(|s| !s.trim().is_empty()) {
        return;
    }
    let mut hints = Vec::new();
    if view.viewer != view.speaker {
        hints.push(format!("Player {} chooses", view.speaker));
        if view.votes[usize::from(view.viewer - 1)].is_none() {
            hints.push("Click to suggest".to_owned());
        }
    }
    for (i, &vote) in view.votes.iter().enumerate() {
        let Some(n) = vote else { continue };
        hints.push(if usize::from(view.viewer) == i + 1 {
            format!("You suggested {n}")
        } else {
            format!("P{} suggests {n}", i + 1)
        });
    }
    if !hints.is_empty() {
        line.line = format!("{}  ·  {}", hints.join("  ·  "), line.line);
        line.has_voice = false;
    }
}

/// Override only the movie's mode. The local world must stay a paused replica.
pub(crate) fn show(world: &World, tree: &mut Tree, mut local: Option<ConversationView>) {
    if world
        .get_resource::<super::scene::Playback>()
        .is_some_and(|p| p.script_cut)
        && tree.game_mode.is_explore_or_combat()
        && !tree.loading_up
        && !tree.any_screen()
    {
        tree.game_mode = GameMode::Cutscene;
        tree.hud = Hud::Down;
        tree.conversation = None;
        return;
    }
    let Some(guest) = world
        .get_resource::<GuestDialogue>()
        .filter(|_| tree.game_mode.is_explore_or_combat() && !tree.loading_up && !tree.any_screen())
    else {
        if let Some(line) = &mut local
            && let Some(host) = world.get_resource::<super::Hosting>()
            && let Some(view) = &host.dialogue.view
            && host.dialogue.presentation == world.get_resource::<Dialogue>().and_then(|d| d.mode.presentation())
            && line.responses.len() == view.replies.len()
        {
            annotate(line, view);
        }
        tree.conversation = local;
        return;
    };
    let view = &guest.view;
    tree.game_mode = GameMode::Dialog;
    tree.hud = Hud::Down;
    let mut shown = ConversationView {
        line: view.line.clone(),
        responses: view.replies.iter().map(|text| (text.clone(), 0)).collect(),
        // Keep the host text visible even if a local language bank is missing.
        has_voice: false,
        voice_over: true,
        ..local.unwrap_or_default()
    };
    annotate(&mut shown, view);
    if tree.conversation.as_ref() != Some(&shown) {
        tree.conversation = Some(shown);
        tree.responses_shown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paragon_core::{
        conversation::{
            Files,
            file::{ConversationFile, FileLine},
            walk::Talk,
        },
        gui::ConversationRequest,
        world::{World as Rules, state::object::ObjectType},
    };
    use std::sync::Arc;

    struct Conversation;
    impl Files for Conversation {
        fn open(&self, name: &str) -> Option<Arc<ConversationFile>> {
            Some(Arc::new(ConversationFile {
                name: name.into(),
                starts: vec![0],
                lines: vec![
                    Some(FileLine {
                        text: 10,
                        inline_text: Some("A message?".into()),
                        children: vec![1],
                        ..default()
                    }),
                    Some(FileLine {
                        player: true,
                        text: 11,
                        inline_text: Some("For the guard.".into()),
                        ..default()
                    }),
                ],
                ..default()
            }))
        }
        fn text_empty(&self, id: u32) -> bool {
            id == u32::MAX
        }
    }

    #[test]
    fn guest_can_answer_only_their_own_current_npc_prompt() {
        let mut game = Rules::default();
        let area = game.add(ObjectType::Area, "a", "a", game.module(), default());
        let owner = game.add(ObjectType::Creature, "guard", "guard", area, default());
        let hero = game.hero();
        game.put_in_area(hero, area);
        game.game_mode_controller_mut().set_mode_for_test(GameMode::Dialog);
        let request = ConversationRequest {
            owner,
            other: hero,
            file: "gate".into(),
            ..default()
        };
        let mut dialogue = Dialogue::default();
        let mut barks = default();
        let talks = Talks::default();
        let mut scripts = crate::conversation::dialogue::rules_host::Installed {
            install: &crate::test_support::empty_install(),
            cache: &mut default(),
            talks: Some(&talks),
        };
        let mut talk = Talk {
            world: &mut game,
            files: &Conversation,
            scripts: &mut scripts,
        };
        assert!(dialogue.mode.accept(&mut talk, &mut barks, request.clone(), None));
        dialogue.mode.enter(&mut talk, &mut barks);
        dialogue
            .mode
            .line_voiced_with_barks(&mut talk, &mut barks, (Some(owner), true, Some(5.), false), 0.);
        dialogue.mode.skip(&mut talk, &mut barks, None);
        let world = game.ecs_mut();
        world.insert_resource(talks);
        world.insert_resource(dialogue);
        world.init_resource::<DialogueInput>();

        let mut session = HostDialogue::default();
        let reply = |generation, choice| Input {
            reply: Some((generation, choice)),
            ..default()
        };
        let number = |id: u64| -> Option<u8> {
            match id {
                91 | 912 => Some(2),
                73 | 74 => Some(3),
                809 => Some(4),
                _ => None,
            }
        };
        let idle = Input::default();
        session.update_players(world, &[(91, reply(1, 1)), (73, idle), (809, idle)], number);
        assert!(world.resource::<DialogueInput>().0.is_none(), "host's turn");
        let current = world.resource::<Dialogue>();
        assert!(!session.listen(current, 1, true), "host owns an ordinary story prompt");
        let suggestion = session.view.as_ref().unwrap();
        assert_eq!(suggestion.votes, [None, Some(1), None, None]);
        let mut line = ConversationView::default();
        annotate(&mut line, suggestion);
        assert!(line.line.contains("P2 suggests 1"));

        world.insert_resource(GuestConversation(request, 73));
        session.update_players(world, &[(91, idle), (73, idle), (809, idle)], number);
        let mut frame = Snapshot::default();
        session.publish(&mut frame, 73);
        let view = frame.dialogue.take().unwrap();
        assert_eq!((view.speaker, view.viewer, view.guest_turn), (3, 3, true));
        assert_eq!(view.votes, [None; 4], "votes cannot survive a change of speaker");
        assert_eq!(view.line, "A message?");
        assert_eq!(view.replies, ["For the guard."]);
        session.publish(&mut frame, 91);
        let listener = frame.dialogue.take().unwrap();
        assert_eq!((listener.speaker, listener.viewer, listener.guest_turn), (3, 2, false));
        let current = world.resource::<Dialogue>();
        assert!(session.listen(current, 0, true), "the listener may not skip");
        assert!(session.listen(current, 2, true), "an invalid vote is swallowed");
        assert_eq!(session.view.as_ref().unwrap().votes, [None; 4]);
        assert!(session.listen(current, 1, true));
        assert!(!session.listen(current, 1, false), "host takes over on disconnect");
        let g = view.generation;
        session.update_players(
            world,
            &[(91, reply(g, 1)), (73, reply(g - 1, 1)), (809, reply(g, 1))],
            number,
        );
        assert!(world.resource::<DialogueInput>().0.is_none());
        session.publish(&mut frame, 73);
        let voted = frame.dialogue.take().unwrap();
        assert_eq!(voted.generation, g, "a vote does not change the prompt");
        assert_eq!(voted.votes, [Some(1), Some(1), None, Some(1)]);
        let mut line = ConversationView::default();
        annotate(&mut line, &voted);
        assert!(line.line.contains("P1 suggests 1"));
        assert!(line.line.contains("P4 suggests 1"));

        session.update_players(world, &[(912, idle), (73, reply(g, 2)), (809, reply(g, 0))], number);
        assert_eq!(session.view.as_ref().unwrap().votes, [Some(1), None, None, Some(1)]);
        assert!(world.resource::<DialogueInput>().0.is_none());
        session.update_players(world, &[(912, idle), (73, reply(g, 1)), (809, idle)], number);
        assert_eq!(world.resource::<DialogueInput>().0, Some(1));
        world.resource_mut::<DialogueInput>().0 = None;
        session.update_players(world, &[(912, idle), (74, reply(g, 1)), (809, idle)], number);
        let fallback = session.view.as_ref().unwrap();
        assert_eq!(fallback.speaker, 1, "a new occupant never inherits the conversation");
        assert_ne!(fallback.generation, g);
        assert_eq!(fallback.votes, [None; 4]);
        assert!(world.resource::<DialogueInput>().0.is_none());
        assert!(!session.listen(world.resource::<Dialogue>(), 1, true));
    }

    #[test]
    fn native_guest_movie_shows_live_text_and_only_sends_current_clicks_or_key_presses() {
        let mut game = Rules::default();
        game.game_mode_controller_mut().set_mode_for_test(GameMode::Explore);
        let world = game.ecs_mut();
        let frame = |generation, guest_turn| {
            GuestUpdate::World(Arc::new(Snapshot {
                dialogue: Some(DialogueView {
                    guest_turn,
                    speaker: if guest_turn { 2 } else { 1 },
                    viewer: 2,
                    votes: [None; 4],
                    generation,
                    line: "A message?".into(),
                    replies: vec!["Yes.".into(), "No.".into()],
                }),
                ..default()
            }))
        };
        let offer = frame(7, true);
        assert!(receive(world, &offer).is_none());
        let mut tree = Tree {
            game_mode: GameMode::Explore,
            ..default()
        };
        show(world, &mut tree, None);
        assert!(tree.screen_open("conversation"));
        assert_eq!(tree.get("Conversation.NPCLine").as_deref(), Some("A message?"));
        assert_eq!(tree.get("Conversation.Responses.1.Text").as_deref(), Some("No."));
        assert_eq!(rules::rules(world).game_mode_controller().mode(), GameMode::Explore);
        assert!(consume(world, "Conversation.SelectResponse", "1"));
        assert_eq!(receive(world, &offer).unwrap().reply, Some((7, 2)));
        assert!(receive(world, &offer).is_none());
        let mut keys = ButtonInput::default();
        keys.press(KeyCode::Digit1);
        world.resource_mut::<GuestDialogue>().keys(&keys);
        assert_eq!(receive(world, &offer).unwrap().reply, Some((7, 1)));
        assert!(consume(world, "Conversation.SelectResponse", "0"));
        let next = frame(8, true);
        assert!(receive(world, &next).is_none(), "late click");
        assert!(consume(world, "GameModeController.SkipDialogMessage", ""));
        assert_eq!(receive(world, &next).unwrap().reply, Some((8, 0)));
        let spectator = frame(9, false);
        assert!(receive(world, &spectator).is_none());
        assert!(consume(world, "Conversation.SelectResponse", "0"));
        assert_eq!(receive(world, &spectator).unwrap().reply, Some((9, 1)));
        assert!(consume(world, "GameModeController.SkipDialogMessage", ""));
        assert!(receive(world, &spectator).is_none());
        assert!(receive(world, &GuestUpdate::Offline).is_none());
        assert!(!world.contains_resource::<GuestDialogue>());
    }
}
