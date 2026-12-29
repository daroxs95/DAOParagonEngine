# Co-op networking decision

**Protocol 9 uses a host-authoritative simulation with a shared client update.** Every machine advances the engine’s normal frame. The host validates commands and commits their consequences once. Each player’s game consumes native presentation events and reconciles continuous state against the host. A late packet never rewinds the campaign.

This is a listen server. Player 1 plays in the same process that runs the world. The native four-character party bar sets the current player limit. A four-player session needs four available characters for everyone to move independently. See the [player guide](COMPANION_COOP.md) for setup.

## Why this design

A separate guest update skipped engine systems even when the network had delivered the right data. For example, an active conversation could leave the exploration camera in control. The engine now makes one authority decision at the frame boundary. Rendering and animation use the same schedules and mode transitions for local and network play.

| Model | What a late input costs | Decision |
| --- | --- | --- |
| Deterministic lockstep | Everyone waits for the slowest participant, or plays with a fixed input delay. All peers must reproduce identical results. | Unacceptable for drop-in play and real-time combat. |
| Whole-world rollback | Restore an earlier state, insert the late input and replay all intervening ticks without repeating external effects. | Requires a deterministic, complete and fast restore path that the engine lacks. |
| Full snapshots with passive clients | A guest waits for the round trip before seeing motion. Obsolete states can queue behind a slow read. | Useful as a recovery format. Too much repeated work for the steady state. |
| **Shared client update with host authority** | The host processes an available input on its next frame. Guests play native effects once and correct continuous state from the host. Other guests keep playing. | Preserves a single campaign history and keeps native targeting, combat, animation, cinematics and script rules. |

[GGPO’s rollback description](https://www.ggpo.net/) identifies the ability to save, restore and simulate a frame without rendering as prerequisites. In this engine, a campaign save [omits engine events and command sub-actions](../crates/paragon-engine/src/save/savegame.rs). Module replacement [preserves process random streams and the frame clock](../crates/paragon-core/src/app/client_exo_app.rs). The [world pass](../crates/paragon-engine/src/scripting/world_pass.rs) uses elapsed frame time and [area preparation](../crates/paragon-engine/src/world/transition.rs) runs asynchronously. Reloading a save and replaying inputs could therefore change a script result or duplicate a quest operation. Use campaign saves only at scene boundaries and for explicit synchronization.

Reconsider whole-world rollback only after a fixed-step simulation can restore all relevant state, defer or deduplicate side effects, and reproduce matching per-tick state hashes across machines. The replay cost would also have to fit the frame budget at the maximum rewind depth.

## Where authority lives

The transport delivers input and results. The engine keeps one [frame schedule](../crates/paragon-core/src/frame/schedule.rs) and one [world pass](../crates/paragon-engine/src/scripting/world_pass.rs). The role of a machine is independent of which character it currently controls. A guest remains a guest while a menu is open, a connection stalls or a loading screen fades out.

| Work | Where it runs | Reason |
| --- | --- | --- |
| Local input, HUD, camera, visibility, look-at, tilt, sound, overlay completion and animation blending | Each player’s normal client pass and mode systems | They use that machine’s view, frame time, installed assets and local animation graph. |
| Cooldown countdown, quickbar display and melee-ring centres | Every machine, with corrected state from the host | These can advance between publications. A predicted countdown cannot authorize a cast. |
| Movement orders, root displacement, clip triggers, projectile impacts, irreversible object changes, AI and campaign scripts | Host | Running any of these again can move a body twice, apply damage twice or repeat a quest. |
| Loading a checkpoint | Each receiving machine, through the normal loader | The loader constructs the local world. Remote authority applies on the frame that leaves loading, even while the screen is fading. |

The frame’s step list is exhaustively classified. A new step requires an explicit decision about guest execution. Systems inside the client pass that can change the campaign use the same authority check. The guest runs the core client updates with installed tables and no script host. A local menu still uses the normal controller. A host-directed scene publishes the engine’s existing dialogue or cutscene state without invoking campaign entry scripts again.

## What goes over the network

| Information | Delivery | Example |
| --- | --- | --- |
| Player intent | Per-connection controls, with taps consumed once | A player tries to talk to a merchant, move a group or cast a spell. The host checks ownership and applies the native rules. |
| Brief presentation events | Ordered batches committed with the corresponding world update | A body animation, hit overlay, damage indicator, floating text or spell effect. Two identical hits remain two events. |
| Party notifications | Ordered messages to the native UI, including during conversations | Quest banners, approval, money, items received and level-up notices inform the party without granting rewards a second time. |
| A presentation that lasts | Current event, stable serial and playhead | The party is watching a line or an in-engine cut. A new viewer can start the current shot without having seen it begin. |
| Continuous state | Latest full frame or delta per player | Actor position, health, animation, stance, doors, selection and timers. An old position can be superseded. |
| Campaign state | Checkpoint at a synchronization boundary | A player joins, the group travels, a roster changes or the host refreshes the campaign. |

An event-only log starting at connection time cannot tell a new player which actors already exist or how far an ongoing cut has advanced. Sampling only the latest world loses two hits that happen between publications. The two forms of delivery address different failure cases.

The integration point for a new feature is the order that the authoritative game already gives its renderer, audio system or UI. Capture that order after the rules decide the outcome, validate its payload, translate object IDs and deliver it to the same consumer on the other machines. Keep quest scripts, damage calculation, reward grants and inventory mutations on the host. Test repeated events, an omitted world update, a new viewer and a checkpoint with old messages still in flight.

## Following an order

1. **Guest input.** The guest samples controls each render frame. Each connection keeps the latest direction and queues up to eight discrete presses in order. Commands expire after 450 ms. A change of actor invalidates orders for the old actor while preserving pending selection clicks. A right-click shows a local floor ring immediately. The host receives a destination, object ID or ability request. A guest never supplies its resulting position, damage, loot or plot state.
2. **Host processing.** Each connection has its own queue. The host consumes the available commands in connection order after local input and before its native world pass. It checks actor ownership, activity, targets, pause state and command-specific rules. The host builds an OrderGroup from that connection’s claimed characters. The same primary-click and formation handlers serve every player without temporarily replacing Player 1’s selection. A successful talk order records its initiator before scripts run. The host processes all guests before capturing any view. The regular world pass advances the game, including AI near each guest.
3. **Replication.** The host targets a 33 ms publication interval, retaining the fractional time left over at frame boundaries. A long host frame produces one current publication. This rate is independent of the native simulation timestep. Each guest receives the party and nearest relevant objects, capped at 128 units and 128 props, with its own selection, aim, timers, destinations and equipment results.
4. **Presentation.** The guest maps IDs to objects already loaded from its checkpoint. It can substitute a unique matching tag, template and party role for a changed creature ID. Unknown unit records cannot spawn an object. The shared frame then advances the local camera, HUD, animation and scene player. Rendering one snapshot again cannot fire another attack.

### Combat and other brief effects

Body animation orders carry the actor, row, play counter, speed, blend and restart decision from the native Played message. A counter distinguishes two successive attacks that use the same row. The guest maps the actor and stance before dispatching that message to the normal player. The snapshot supplies recovery for a newly visible actor or a late join. A repeated or superseded counter cannot restart a one-shot.

The host observes the existing visual orders, additive animation plays and floating UI requests. A hit can change health, start a reaction, show a spell impact and display damage. Only the health value can safely be replaced by the next value. The other orders wait for the next published world and travel in order, even when an intermediate world frame is replaced. The receiving game resolves the actors and hands the orders to its own native systems. An attached effect keeps its resolved holder until the matching stop or a new checkpoint, even if the holder moves outside the nearby object set.

A guest looking at a book or watching a cut drops brief combat effects that would be stale when play resumes. It continues to process party notices, weapon trail changes and starts and stops for lasting effects. A checkpoint clears pending events and identity mappings. A stalled connection that fills its bounded queue ends independently, so a dropped stop cannot silently leave the other players with inconsistent effects.

The [native message list](../crates/paragon-core/src/world/told.rs) includes both presentation and gameplay instructions. The network accepts an explicit subset of typed presentation data. For example, a quest notification can display a name and a completion flag. It cannot run an arbitrary UI command, execute a script, edit the journal or award an item. Menu state and queueing remain under the local UI’s control.

### What gets predicted

A fresh WASD press on an idle, controllable lead character can preview up to **20 cm over 85 ms**. The guest checks nearby characters, floor height and the native collision sweep first. A blocked or uncertain step stays put. Holding a key cannot start a second speculative step. Movement from the host, a direction change, release, pause, a changed actor or a 160 ms timeout ends the preview.

During motion the guest derives velocity from consecutive authoritative positions and host world time. It can continue that motion for up to **80 ms** beyond a sample. Small errors blend out at render rate. A pause, teleport or discontinuity resets the pose. Click-to-move previews the marker and then uses host-approved formation destinations. The preview expires after 600 ms if the host rejects or replaces the order. The host computes paths and resolves collisions.

Host and guest share the same movement blend and transition code. An active stride can carry a 16-byte mix of stable clip roles and quantized weights. Each machine resolves the roles against its own animation graph, so graph indices can differ. The host’s movement controller distinguishes a repeating stride from a stop, turn or fade into idle. The guest plays the controller’s transition clip once and lets the native animation system blend into idle. Repeating a frame neither restarts that transition nor renews a walking loop. Entering a scene also releases the stride if the last movement frame was superseded.

These bounds limit how far a correction can pull a stationary player back. They also mean long delays are still visible. The client does not run speculative combat, rewind the world or replay an input history. During a long outage it stops extrapolating.

## Connections and recovery

- The in-game lobby uses a helper for discovery and an encrypted iroh stream per guest. The process that owns the title window also loads the approved game. The helper supplies a one-use loopback credential over a private pipe, and a background reader opens the downloaded save in a disposable profile. The exact tracked load must succeed before guest controls activate. Leaving restores the original profile and closes that bridge.
- One prompt can be pending at a time. Its permit is released after the authenticated greeting reaches the game. Existing streams remain independent. A full room stops advertising and reopens when a player leaves. The host gives each connection a new, increasing ID. Player numbers 2–4 can be reused without inheriting a previous player’s orders, character claims or votes.
- The initial campaign waits for the first ready guest. Subsequent lobby approvals take a fresh checkpoint for the arrival while existing players stay in their scene. Area or active roster changes, certain character edits and manual refresh issue a shared checkpoint with a new epoch. Each guest must finish loading before its commands are accepted again. Old commands, pending actions and delta baselines expire at that boundary. Switching to an unrelated save ends hosting.
- The guest sends controls and cumulative frame acknowledgements about every 16 ms. Taps are consumed once. Held movement expires after 450 ms without fresh input. A stalled render frame clears controls while preserving an established connection’s claims. A disconnected player releases only their own group. There is no host migration.
- Each guest has its own writer and latest pending view. At six outstanding world frames the writer waits for an acknowledgement and newer views replace the pending one. With a 33 ms cadence this window covers about 198 ms of updates. Higher latency lowers that connection’s update rate. Reliable, ordered delivery can still stall behind a lost packet. It also lets a delta use the previous frame actually sent on that stream, even if intermediate publications were skipped. On an unordered transport this would require an acknowledged baseline or independent keyframes, as discussed in [Snapshot Compression](https://gafferongames.com/post/snapshot_compression/).

## Who chooses an NPC response

The host tags a validated talk order with the issuing connection. When the matching conversation opens, the host sends the visible line, replies, speaker, votes and a prompt generation to each player. The initiator can choose or skip when the native game permits it. Others, including Player 1, may suggest a visible answer. The host rejects a delayed click from an older prompt and runs the actual dialogue scripts once. Player 1 takes over if the speaker leaves, and handles forced scenes.

The identity of a shot is separate from the prompt generation. Changing a vote or showing replies cannot restart the voice or camera. Revisiting the same line starts a new presentation. Each guest resolves the conversation or cut by a bounded resource key in its own install. The host supplies the chosen line, cast identities, partner, stage and cut time. Ordinary lines use the native speaker camera and voice. Staged lines and script cuts use the native cutscene player, including the camera and actor tracks. The same conversation retains its participants between lines. A large forward jump uses the native seek path. A delayed clock sample never rewinds the shot. Leaving the scene releases its camera and audio before normal world presentation resumes.

### Who controls the camera and animation

The scene event gives the native presenter control of the guest camera for the entire conversation or scripted cut. Gameplay mode stays local so the guest can open a menu without running a second set of campaign scripts. On entry, the camera clears the exploration rig’s orbit, look-at target and collision correction. It defers party retargeting until the scene ends. Otherwise, even a zero-duration rotation can run the old look-at behaviour and turn an authored shot back toward the selected companion. The viewport, shadow splits and near-camera fading also use the scene mode. Closing a local menu leaves that ownership intact.

The host omits unit updates during a scene. The guest uses native dialogue timing for conversations. Scripted cuts hold world time while the cast continues animating. With no active scene, an empty world frame still pauses the replica. Ending the scene releases the hold and restores the local camera. A menu that remains open keeps its own pause.

### Coverage limits

This is an incremental integration. There is still guest-specific code for sampling controls, selection, movement prediction, menus and translating replicated state. Only registered presentation orders cross the network. A fresh join cannot replay past one-shots. Persistent ground effects, arbitrary script-created objects, prerecorded replacement movies and a scene that starts before a new area checkpoint is available can still differ. The guest needs matching game files and DLC. Loot, merchant transactions, crafting, travel and saves still require Player 1. Live quest and inventory changes outside the replicated fields may require a checkpoint.

[Larian’s description of multiplayer dialogue](https://forums.larian.com/ubbthreads.php?Number=872956&ubb=showflat) informed the initiator and voting rules. [Valve’s Dota 2 update notes](https://www.dota2.com/news/updates/16749/) describe reducing repeated cosmetic data and network encoding work. These are design references. Neither establishes the underlying simulation protocol for this engine.

## Wire format and measurement

All game and helper binaries must agree on version 9. The handshake, LAN discovery and encrypted game and lobby routes reject incompatible builds. A record has a one-byte kind, a four-byte epoch and a four-byte payload length. Initial state, changes to object identity or membership, dialogue or scene changes and every 60th subsequent update use full snapshots. Larger keyframes use zlib when it saves space. World deltas contain a numbered baseline, host time, change masks and absolute replacement values. Stable ID order avoids resending unchanged objects as their distance ranking changes. A wrong baseline, bad length, invalid numeric value or mismatched epoch terminates that stream.

Kind 5 carries up to 64 presentation orders in at most 64 KiB. These batches precede their world record. The receiver stages them until the matching world validates and publishes both under one lock. A render poll between packets sees the previous complete update. Checkpoint replacement drops staged and unread events. Each end bounds the backlog at 1,024 orders per connection. Only world frames count toward baseline numbers and acknowledgements. During a scene the frame time field carries the cut’s playhead in milliseconds. Ordinary conversation lines have no cut clock.

The [reproducible codec test](../crates/paragon-coop/src/transport.rs) moves and rotates four characters among 128 units and 128 props. It decodes every update and checks equality against the source state.

| One guest, 300 world updates | Bytes including record headers |
| --- | ---: |
| Full JSON every update | 13,822,156 |
| Five keyframes and 295 deltas | 50,399 |

The test measures application records for a synthetic, stable scene. It excludes the initial save, upstream controls, transport overhead and retransmissions. Combat, roster changes and different areas can produce more data. These figures do not measure frame rate or internet latency.

Run from the repository root with the usual [build prerequisites](../dev/BUILD.md).

```sh
cargo test --locked -p paragon-coop --features internet --lib wire_cost -- --nocapture
cargo test --locked -p paragon-coop --features internet --lib
cargo test --locked -p paragon-engine --features coop --lib coop::
cargo test --locked -p paragon-engine --features coop --lib modes::tests
```

The loopback tests exercise three guests, a refused fourth guest, late joins, delayed acknowledgements, checkpoint barriers and slot reuse. The movement test follows a 25 Hz host on a 100 Hz guest through a skipped and repeated sample, then checks the stop bound and pause.

### Release verification on macOS

**Protocol 9.** Two game processes loaded a disposable four-character save. A third player joined over loopback using the game protocol. Player 3 initiated a conversation with Janar and received the speaker’s choices. Player 2’s camera switched from exploration to the native cut player. Two captures of the same greeting at 0.33 and 1.13 seconds showed a change in Janar’s gaze and arm position. Player 3 declined the offer. Player 2 returned to exploration with the original character, and Player 3 retained a different character. A capture of the installed build taken 19 seconds after choices appeared showed all four replies on Player 2’s screen and identified Player 3 as the decision maker. A separate movement run recorded a start, a blended stride, a stop and an idle pose after a 1.6 metre move.

The local suites cover the shared frame, authority through loading and menus, control reassignment, split event delivery, the cutscene clock, and animation graphs with different node indices. The loopback run does not measure internet latency or cover every campaign interaction.

**Protocol 8.** An isolated campaign used two game processes and a third player connected through the loopback protocol. On the old build, 18 dialogue keyframes carried no scene. On the new build, Player 3 initiated the conversation and chose the fourth reply. The host published five distinct scene events. Player 2’s trace switched from exploration to the native cut player, advanced from 0.3 to 1.1 seconds in the same shot and returned to exploration.

Separate two-process runs gave Player 2 control of the hero and then a companion. Both animation traces went from idle through the start transition and stride back to idle after movement stopped. Those initial checks covered engine state. The fixture had audio disabled. Native voice dispatch was tested separately with a test tone.

**Camera regression.** The active camera driver and cut time alone missed a framing error. In Janar’s shop, Player 2 saw the wall while the cut player was advancing. Opening the local menu cleared the exploration camera’s look-at target and revealed the intended composition. The regression test measures the rendered camera’s forward vector for both dialogue and scripted shots, including a queued retarget and a menu round trip. Other tests cover the cinematic viewport, character visibility and animation clock.

In an isolated three-player run, the previous protocol 8 host and a rebuilt guest framed Janar over the player’s shoulder while Player 3 chose a response. Player 2’s camera heading matched the host at approximately −1.27 radians during the greeting, compared with −0.55 on the previous guest build. Captures at 0.33 and 1.13 seconds showed Janar changing his expression and moving his arm. The reply list stayed visible with the correct framing and no menu intervention. In a separate run with both games rebuilt, Player 3 declined the offer and Player 2 returned to the exploration camera and HUD.

**Earlier lobby and connection checks.** These predate protocol 8.

- A game host and a guest joined through the title menu with an isolated four-character campaign. Two additional protocol clients connected through separate encrypted helpers. All three guests received distinct companions. The first guest’s local marker matched the host’s destination, the character moved, and Escape returned that guest to the original title and profile while the host kept running.
- A guest sent a native NPC interaction, received five options as Player 2 and advanced the conversation with a visible response. In another run Player 3 initiated the conversation. The rendered Player 2 window displayed all five options and identified Player 3 as the decision maker.
- A second four-player check ran four game windows on one Mac. Players 2, 3 and 4 joined the same host through the title menu and received distinct characters. Player 4’s preview and confirmed marker matched. Player 4 moved, opened the Escape menu and returned to the title while Players 2 and 3 kept receiving updates. The first attempt timed out during startup. The successful run briefly suspended two guest processes to let the fourth window catch up. This checks session behavior only.
- Separate relay tests used synthetic checkpoints for denial, approval, disconnect and rejoin. A geographically distributed four-person playtest remains useful for evaluating input latency and frame pacing.

## Implementation map

| Concern | Code |
| --- | --- |
| Lobby, connection lifetime and isolation | [Title loading](../crates/paragon-engine/src/coop/title/guest.rs), [approval](../crates/paragon-coop/src/launch/lobby.rs), [bridges](../crates/paragon-coop/src/launch/internet.rs) |
| Commands, per-peer flow control and encoding | [Queues](../crates/paragon-coop/src/lib.rs), [transport](../crates/paragon-coop/src/transport.rs), [deltas](../crates/paragon-coop/src/delta.rs) |
| Shared simulation and reconciliation | [Frame ordering](../crates/paragon-engine/src/coop/mod.rs), [ownership](../crates/paragon-engine/src/coop/party.rs), [movement](../crates/paragon-engine/src/coop/replica.rs), [dialogue](../crates/paragon-engine/src/coop/dialogue.rs) |
| Native event integration | [Wire orders](../crates/paragon-coop/src/presentation.rs), [effects and hit reactions](../crates/paragon-engine/src/coop/events.rs), [conversation and cut playback](../crates/paragon-engine/src/coop/scene.rs) |
