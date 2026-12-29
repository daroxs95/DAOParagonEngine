# Co-op networking decision

**Decision for protocol 7** — Run one authoritative campaign simulation on Player 1’s machine. Each of up to three guests predicts the start of its own movement, advances visible motion between host samples and corrects toward confirmed poses. The host resolves every gameplay command. A late packet never rewinds the campaign.

This is a listen server. Player 1 plays in the same process that runs the world. The native four-character party bar sets the current player limit. A four-player session needs four available characters for everyone to move independently. See the [player guide](COMPANION_COOP.md) for setup.

## Why this design

The earlier guest repeatedly eased toward a fixed position until another full snapshot arrived. At a higher render rate than the network rate, that produces a cycle of acceleration and deceleration even on a clean connection. The old lobby also had one approval permit that was held for the life of the connection. Fixing either issue alone would leave the other in place.

| Model | What a late input costs | Decision |
| --- | --- | --- |
| Deterministic lockstep | Everyone waits for the slowest participant, or plays with a fixed input delay. All peers must reproduce identical results. | Unacceptable for drop-in play and real-time combat. |
| Whole-world rollback | Restore an earlier state, insert the late input and replay all intervening ticks without repeating external effects. | Requires a deterministic, complete and fast restore path that the engine lacks. |
| Full snapshots with passive clients | A guest waits for the round trip before seeing motion. Obsolete states can queue behind a slow read. | Useful as a recovery format. Too much repeated work for the steady state. |
| **Host simulation with local prediction and reconciliation** | The host processes an available input on its next frame. The guest corrects a short visual prediction. Other guests keep playing. | Preserves a single campaign history and keeps native movement, targeting, combat and script rules. |

[GGPO’s rollback description](https://www.ggpo.net/) identifies the ability to save, restore and simulate a frame without rendering as prerequisites. In this engine, a campaign save [omits engine events and command sub-actions](../crates/paragon-engine/src/save/savegame.rs). Module replacement [preserves process random streams and the frame clock](../crates/paragon-core/src/app/client_exo_app.rs). The [world pass](../crates/paragon-engine/src/scripting/world_pass.rs) uses elapsed frame time and [area preparation](../crates/paragon-engine/src/world/transition.rs) runs asynchronously. Reloading a save and replaying inputs could therefore change a script result or duplicate a quest operation. Use campaign saves only at scene boundaries and for explicit synchronization.

Reconsider whole-world rollback only after a fixed-step simulation can restore all relevant state, defer or deduplicate side effects, and reproduce matching per-tick state hashes across machines. The replay cost would also have to fit the frame budget at the maximum rewind depth.

## Following an order

1. **Guest input.** The guest samples controls each render frame. A right-click shows a local floor ring immediately. The host receives a destination, object ID or ability request. A guest never supplies its resulting position, damage, loot or plot state.
2. **Host processing.** Each connection has its own queue. The host consumes the available commands in connection order after local input and before its native world pass. It checks actor ownership, activity, targets, pause state and command-specific rules. It processes all guests before capturing any view. The regular world pass advances the game, including AI near each guest.
3. **Replication.** The host targets a 33 ms publication interval, retaining the fractional time left over at frame boundaries. A long host frame produces one current publication. This rate is independent of the native simulation timestep. Each guest receives the party and nearest relevant objects, capped at 128 units and 128 props, with its own selection, aim, timers, destinations and equipment results.
4. **Presentation.** The guest maps those IDs to objects already loaded from its checkpoint. It can substitute a unique matching tag, template and party role for a changed creature ID. Unknown records cannot spawn an object or load a file. The guest runs its local camera, HUD and animation while skipping the second gameplay pass. Repeated renders of one snapshot advance motion without replaying attacks or applying combat events.

### What gets predicted

A fresh WASD press on an idle, controllable lead character can preview up to **20 cm over 85 ms**. The guest checks nearby characters, floor height and the native collision sweep first. A blocked or uncertain step stays put. Holding a key cannot start a second speculative step. Movement from the host, a direction change, release, pause, a changed actor or a 160 ms timeout ends the preview.

During motion the guest derives velocity from consecutive authoritative positions and host world time. It can continue that motion for up to **80 ms** beyond a sample. Small errors blend out at render rate. A pause, teleport or discontinuity resets the pose. Click-to-move previews the marker and then uses host-approved formation destinations. The preview expires after 600 ms if the host rejects or replaces the order. The host computes paths and resolves collisions.

These bounds limit how far a correction can pull a stationary player back. They also mean long delays are still visible. The client does not run speculative combat, rewind the world or replay an input history. During a long outage it stops extrapolating.

## Connections and recovery

- The in-game lobby uses a helper for discovery and an encrypted iroh stream per guest. The process that owns the title window also loads the approved game. The helper supplies a one-use loopback credential over a private pipe, and a background reader opens the downloaded save in a disposable profile. The exact tracked load must succeed before guest controls activate. Leaving restores the original profile and closes that bridge.
- One prompt can be pending at a time. Its permit is released after the authenticated greeting reaches the game. Existing streams remain independent. A full room stops advertising and reopens when a player leaves. The host gives each connection a new, increasing ID. Player numbers 2–4 can be reused without inheriting a previous player’s orders, character claims or votes.
- The initial campaign waits for the first ready guest. Subsequent lobby approvals take a fresh checkpoint for the arrival while existing players stay in their scene. Area or active roster changes, certain character edits and manual refresh issue a shared checkpoint with a new epoch. Each guest must finish loading before its commands are accepted again. Old commands, pending actions and delta baselines expire at that boundary. Switching to an unrelated save ends hosting.
- The guest sends controls and cumulative frame acknowledgements about every 16 ms. Taps are consumed once. Held movement expires after 450 ms without fresh input. A stalled render frame clears controls while preserving an established connection’s claims. A disconnected player releases only their own group. There is no host migration.
- Each guest has its own writer and latest pending view. At six outstanding world frames the writer waits for an acknowledgement and newer views replace the pending one. With a 33 ms cadence this window covers about 198 ms of updates. Higher latency lowers that connection’s update rate. Reliable, ordered delivery can still stall behind a lost packet. It also lets a delta use the previous frame actually sent on that stream, even if intermediate publications were skipped. On an unordered transport this would require an acknowledged baseline or independent keyframes, as discussed in [Snapshot Compression](https://gafferongames.com/post/snapshot_compression/).

## Who chooses an NPC response

The host tags a validated talk order with the issuing connection. When the matching conversation opens, the host sends the visible line, replies, speaker, votes and a prompt generation to each player. The initiator can choose or skip when the native game permits it. Others, including Player 1, may suggest a visible answer. The host rejects a delayed click from an older prompt and runs the actual dialogue scripts once. Player 1 takes over if the speaker leaves, and handles forced scenes. Guests receive text and choices. Cinematic camera direction and voice playback remain local to the host.

[Larian’s description of multiplayer dialogue](https://forums.larian.com/ubbthreads.php?Number=872956&ubb=showflat) informed the initiator and voting rules. [Valve’s Dota 2 update notes](https://www.dota2.com/news/updates/16749/) describe reducing repeated cosmetic data and network encoding work. These are design references. Neither establishes the underlying simulation protocol for this engine.

## Wire format and measurement

All game and helper binaries must agree on version 7. A world record has a one-byte kind, a four-byte epoch and a four-byte payload length. Initial state, changes to object identity or membership, dialogue changes and every 60th subsequent update use full snapshots. Larger keyframes use zlib when it saves space. Other records contain a numbered baseline, host time, change masks and absolute replacement values. Stable ID order avoids resending unchanged objects as their distance ranking changes. A wrong baseline, bad length, invalid numeric value or mismatched epoch terminates that stream.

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
```

The loopback tests exercise three guests, a refused fourth guest, late joins, delayed acknowledgements, checkpoint barriers and slot reuse. The movement test follows a 25 Hz host on a 100 Hz guest through a skipped and repeated sample, then checks the stop bound and pause.

### Release verification on macOS

- A game host and a guest joined through the title menu with an isolated four-character campaign. Two additional protocol clients connected through separate encrypted helpers. All three guests received distinct companions. The first guest’s local marker matched the host’s destination, the character moved, and Escape returned that guest to the original title and profile while the host kept running.
- A guest sent a native NPC interaction, received five options as Player 2 and advanced the conversation with a visible response. In another run Player 3 initiated the conversation. The rendered Player 2 window displayed all five options and identified Player 3 as the decision maker.
- A second four-player check ran four game windows on one Mac. Players 2, 3 and 4 joined the same host through the title menu and received distinct characters. Player 4’s preview and confirmed marker matched. Player 4 moved, opened the Escape menu and returned to the title while Players 2 and 3 kept receiving updates. The first attempt timed out during startup. The successful run briefly suspended two guest processes to let the fourth window catch up. This checks session behavior only.
- Separate relay tests used synthetic checkpoints for denial, approval, disconnect and rejoin. A geographically distributed four-person playtest remains useful for evaluating input latency and frame pacing.

## Implementation map

| Concern | Code |
| --- | --- |
| Lobby, connection lifetime and isolation | [Title loading](../crates/paragon-engine/src/coop/title/guest.rs), [approval](../crates/paragon-coop/src/launch/lobby.rs), [bridges](../crates/paragon-coop/src/launch/internet.rs) |
| Commands, per-peer flow control and encoding | [Queues](../crates/paragon-coop/src/lib.rs), [transport](../crates/paragon-coop/src/transport.rs), [deltas](../crates/paragon-coop/src/delta.rs) |
| Host simulation and guest presentation | [Frame ordering](../crates/paragon-engine/src/coop/mod.rs), [ownership](../crates/paragon-engine/src/coop/party.rs), [movement](../crates/paragon-engine/src/coop/replica.rs), [dialogue](../crates/paragon-engine/src/coop/dialogue.rs) |
