# Native companion co-op

Both players run the same Windows x64 build of **paragon.exe**. Each PC renders its own 3D world, HUD and camera from a local installation of Dragon Age: Origins. Player 1 runs the campaign. Player 2 controls an existing companion. This is an experimental engine fork.

## Try both windows on one PC

1. Open the **dist** folder in the checkout, or extract the Windows ZIP into its own folder. Keep all three EXE files together.
2. Double-click **Test two games.cmd**. The launcher copies the latest save into a temporary profile, opens Player 1 and starts a second copy for Player 2. Wait through both loading screens.
3. Click the **Player 2** window. Hold **W** to walk, **Q** to orbit, then press **Tab** to change companions. The host should see the companion move and keep its own camera. Click the Player 1 window to drive the host.
4. Close both games using their window close buttons. Let the launcher exit normally so it can clear temporary files. This local test discards progress. It mutes the second game and only uses loopback.

Use a save in a playable area with the hero selected and at least one other living, controllable party member. To try another save, open PowerShell in the folder containing the EXEs and run `.\companion-host.exe --pair 2` for the second newest. Replace 2 with any positive save index. Only the focused game receives keyboard input.

## Two PCs over the internet

Each PC needs the same build, a working installation of Dragon Age: Origins and the DLC used in the save. Run the game once on each PC to set up the local profile. Use matching content and disable custom overrides. The launchers disable Paragon mods. No game files are included here.

1. Connect the two machines to a private [Tailscale network](https://tailscale.com/download/windows) where they can see each other. Use the standard Windows installation. The guest must be able to reach TCP **39772** on the host's [Tailscale IPv4 address](https://tailscale.com/docs/concepts/tailscale-ip-addresses). Keep the port closed on the public internet. No port forwarding or web server is required.
2. **Player 1** should back up the campaign and run **companion-host.exe**. Choose a numbered save. The host uses the real profile and can save progress. Leave the console open and share the entire private `DAO2:` invitation only with Player 2.
3. **Player 2** runs **companion-join.exe**, pastes the code and presses Enter. The game opens and loads the host's save in a temporary profile. The host briefly holds the game while Player 2 loads. If the save was already paused, Player 1 can resume it.
4. To reconnect, run the join launcher again with the current invitation. To end the session, press **Ctrl+Shift+F12** in Player 1's game or close it. Starting a new host creates a new code. Loading another save requires a new session.

**Privacy.** Only play with a trusted friend. The guest receives the selected PC save, including character and campaign data, plus refreshed checkpoints. Treat these as copies the other player can retain. The launcher cleans up its own temporary profile on a normal exit. The protocol relies on the private network for encryption. An invitation grants access to the open session. Do not post the code or console screenshots. The executable files are unsigned.

## Controls

| Player 2 | Action |
| --- | --- |
| W A S D | Move relative to the guest camera |
| Right-click nearby ground | Steer toward a reachable point for up to six seconds |
| Q / E or drag the right mouse button | Rotate the local camera |
| Up / Down, mouse wheel or + / − | Tilt or zoom |
| Tab | Cycle eligible companions |
| T | Cycle the companion's detected enemies within 25 m. The selected name appears in the game. |
| Space or right-click a hostile | Attack the selected enemy, or the nearest detected enemy if none is selected |
| R | Request an offensive ability from the current quickbar |
| 1 through 0 or click a quickbar slot | Request that slot's eligible offensive ability against the selected or nearest target |

Target selection clears on pause, companion change or loss of the target. Right-clicking an enemy requests an attack using the same targeting rules as Space. Use T to choose a different target. A notice in the guest window explains when Player 1 is in a menu, conversation or cutscene.

Player 1 uses the normal game controls. Host selection takes priority. If the host selects Player 2's companion, the guest switches to another eligible companion or waits. Select the hero alone to free the other party members. Only the host manages dialogue, inventory, saves, party changes, pauses and travel. A guest cannot create a character, select the hero or issue arbitrary commands. Guest controls currently require a mouse and keyboard.

## What syncs

The host runs AI, movement, combat and campaign scripts. On connection the guest loads the chosen save and maps host IDs onto matching local actors. While playing, the host sends positions, facing, health, stamina, combat state and animation information for the party and nearby creatures, up to 128 total. The guest sends bounded control inputs. Both directions use TCP at about 30 updates per second. Stale movement expires. Each checkpoint starts a fresh sequence of inputs.

Area changes request a fresh checkpoint from the host. **Ctrl+Shift+F11** on the host requests a refresh while both players are in play. This reloads the guest's view and briefly pauses the host. It keeps the guest's camera angle and returns them to their chosen companion if the companion is still eligible. Use it if doors, new creatures or local scenery differ. Live quest changes, conversations, cutscenes, spawned objects, visual effects and audio cues are incomplete. Long sessions, travel between areas and internet latency need more testing. Save into a separate slot.

## Troubleshooting

- **No companion available.** Select just the hero on Player 1. Leave dialogue and resume play. The guest needs an active, living, controllable party member in the same area.
- **No saves.** Check `Documents\BioWare\Dragon Age\Characters\<character>\Saves\<slot>` for a PC .das file under 64 MiB. The host lists saves newest first.
- **Game files missing.** Set `$env:PARAGON_GAME = 'E:\Games\Dragon Age Origins'` in PowerShell, replacing the example with your installation folder, then start the launcher in that shell.
- **Connection failed.** Check that both Tailscale clients are connected and the host appears in the guest's peer list. Confirm private-network access to TCP 39772 and paste the full current invite. Only one guest can occupy the seat. The local test requires no network setup.
- **The guest fails to load.** Check both builds and DLC, then start a fresh session in a quiet area. If the two-window test is slow, running twice on one PC may exceed the available graphics memory.
- **Separate launchers on one PC.** For a manual loopback test use `.\companion-host.exe --local` and paste its code into `companion-join.exe`. This mode uses the host's actual profile. Use `--pair` for disposable saves.

## Build from this checkout

Follow the prerequisites in `dev/BUILD.md`. In PowerShell from the repository root run

```powershell
.\tools\build.ps1 build --release --locked --features paragon/coop -p paragon -p paragon-coop
.\tools\build.ps1 test --locked -p paragon-coop
.\tools\build.ps1 test --locked --lib -p paragon-engine --features coop coop::
```

Place the three release EXEs and `tools\Test two games.cmd` together. The game runs solo when opened directly. The co-op build does not enable the separate Bevy remote control feature.
