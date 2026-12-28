# Native companion co-op

Both players run the same Windows x64 build of **paragon.exe**. Each PC renders its own world, HUD and camera from a local installation of Dragon Age: Origins. Player 1 hosts the campaign. Player 2 can select and command multiple available party members together, including the hero. This is an experimental engine fork.

## Start from the game

Open the **paragon.exe** in this build's **dist** folder. Choose **Multiplayer** on the title screen, then **Host Game**, **Join Game** or **Test on One PC**. The title window closes when the chosen launcher starts. Use the launcher window to select a save or enter the invite. The separate EXEs and test shortcut work too. Use the same new build on both PCs because group selection requires matching network versions.

## Try both windows on one PC

1. Open the **dist** folder in the checkout, or extract the Windows ZIP into its own folder. Keep all three EXE files together.
2. Double-click **Test two games.cmd**. The launcher copies the latest save into a temporary profile, opens Player 1 and starts a second copy for Player 2. Wait through both loading screens.
3. Click the **Player 2** window. Hold **W** to walk, **Q** to orbit, then press **Tab** to change companions. With two or more companions free, drag a box around them with the left mouse button. Right-click the ground and check that both move on Player 1’s screen. Click the Player 1 window to drive the host.
4. Quit Player 1 to the desktop and let Player 2 and the launcher close automatically. The launcher clears both temporary profiles on normal exit. This local test discards progress, mutes the second game and only uses loopback.

Use a save in a playable area with the hero selected and at least one other living, controllable party member. To try another save, open PowerShell in the folder containing the EXEs and run `.\companion-host.exe --pair 2` for the second newest. Replace 2 with any positive save index. Only the focused game receives keyboard input.

## Two PCs over the internet

Each PC needs the same build, a working installation of Dragon Age: Origins and the DLC used in the save. Run the game once on each PC to set up the local profile. Use matching content and disable custom overrides. The launchers disable Paragon mods. No game files are included here.

1. Player 1 opens **Multiplayer → Host Game**. Back up the campaign and pick a numbered save in the launcher. Press Enter for the latest save. The host plays on the real profile and can save progress.
2. Share the entire private `DAO3:` invite with one trusted friend. Keep the launcher windows open throughout play.
3. Player 2 opens **Multiplayer → Join Game**, pastes the invite and presses Enter. The game loads the host's save in a temporary profile. The host briefly waits while Player 2 loads. No VPN, service account, manual port forwarding or separate networking app is needed.
4. If Player 2 disconnects while the host is still running the session, run the join launcher again with the current invitation. Starting a new host creates a new code. Loading another save requires a new session.

## Pausing and ending a session

- Either player can press **Space** to pause or resume during exploration and combat. You can still select characters, aim and issue orders while tactically paused. No enemy is needed.
- **Esc** opens Player 1's pause menu. Player 2 sees the reason for the pause in the game's own ribbon. Player 1 must close that menu to continue. Player 2's own menu is local.

- **Ctrl+Shift+F12** ends co-op and lets Player 1 continue the campaign solo.
- **Return to the main menu** ends co-op and takes Player 1 to the title screen. **Quit to desktop** closes Player 1's game.

When the session ends, Player 2 sees **Session ended** for four seconds and the guest game closes automatically. The guest profile is temporary. To play together again, choose **Multiplayer** from Player 1's title screen. Each new session starts with a fresh invite or fresh test profiles.

**Privacy.** Only play with a trusted friend. The guest receives the selected PC save, including character and campaign data, plus refreshed checkpoints. Treat these as copies the other player can retain. The launcher cleans up its own temporary profile on a normal exit. The internet launchers use [iroh](https://docs.iroh.computer/concepts/nat-traversal) to make an encrypted connection. It can start through a relay and switch to a direct link between the two PCs. A peer can learn your IP. [Relays can see connection metadata](https://docs.iroh.computer/about/faq), including addresses and peer IDs. The [public relay service](https://docs.iroh.computer/add-a-relay) is for development and testing. Network restrictions and rate limits may cause delays or prevent a connection. An invitation grants access to the open session. Do not post the code or console screenshots. The executable files are unsigned.

## Controls

| Player 2 | Action |
| --- | --- |
| W A S D | Move relative to the guest camera |
| Right-click | Move to a ground point, attack a hostile or interact with a world object |
| Q / E or drag the right mouse button | Rotate the local camera |
| Up / Down, mouse wheel or numpad + / − | Tilt or zoom |
| Tab | Cycle available party members |
| F1–F4, a portrait or a character in the world | Select an available party member |
| Left-drag in the world | Select available characters whose feet are inside the box |
| Shift + left-drag | Add characters to your group |
| Shift + click a portrait or character, or Shift + F1–F4 | Add or remove one character |
| Ctrl+A, = or the party selection button | Select all available characters. Press again to keep only the lead |
| Space | Pause or resume for both players |
| 1 through 0, quickbar click or ability book | Use a spell, talent, sustained mode or usable quickbar item |
| Left-click while aiming | Choose a world target, party portrait or ground point as allowed by that ability |
| Alt with a shortcut or quickbar click | Target yourself when the ability allows it |
| T | Cycle detected enemies within 25 m |
| / | Switch weapon sets |
| P / K | Open talents or spells / skills |
| M / J | Open the local area map / journal |
| C / I | Open character records / inventory |
| Esc | Cancel aiming, go back or open the guest's menu |

**Group orders.** WASD moves the selected group. Right-click the ground for a formation move or an enemy for a group attack. The lead character keeps the camera and uses the quickbar, inventory, abilities and interactions. Click a single portrait to go back to one character. Cancel an active targeting cursor before selecting a group.

**Choosing a character.** The host's selection takes priority. If Player 1 takes a member of Player 2's group, the others stay selected. If nobody in the group is available, Player 2 switches to another eligible member or waits. Have Player 1 select a companion alone to free the hero. Selecting the entire party on Player 1 leaves nobody free for Player 2.

**Using an ability.** The host runs the game's normal ability and targeting rules for the character you control. Self-casts can activate immediately. If a cursor appears, choose a valid target or press **Esc** or right-click to cancel. A portrait click while aiming targets that person. Try choosing a friendly spell and clicking a party portrait in a quiet area. Combat, equipment, resource and cooldown requirements still apply.

**Character changes.** Player 2 can equip and unequip items, change quickbar slots and use the level-up screen on their selected character. The host checks these changes and sends an updated checkpoint. The guest may see a loading screen and need to reopen the menu. The backpack is shared. Check the update before making another change.

**Current limits.** Player 2 uses a mouse and keyboard and controls one person at a time. Opening local screens stops movement and combat input for that player. The host handles dialogue choices, party composition, crafting, travel, saving and loading. Use Player 1 for loot and merchant screens, gifts, item destruction and repairs. Starting an interaction from Player 2 does not transfer control of a shared screen. Quitting the guest leaves the host running.

## What syncs

The host runs AI, movement, combat and campaign scripts. On connection the guest loads the chosen save and maps host IDs onto matching local actors. While playing, the host sends positions, facing, health, stamina, combat state and animation information for the party and nearby creatures, up to 128 total. The guest sends bounded control inputs. The game sends about 30 updates per second. The launchers carry the local game traffic between PCs over an encrypted stream. Stale movement expires. Each checkpoint starts a fresh sequence of inputs.

Area changes request a fresh checkpoint from the host. **Ctrl+Shift+F11** on the host requests a refresh while both players are in play. This reloads the guest's view and briefly pauses the host. It keeps the guest's camera angle and restores the members of their group who are still eligible. Use it if doors, new creatures or local scenery differ. Live quest changes, conversations, cutscenes, spawned objects, visual effects and audio cues are incomplete. Long sessions, travel between areas and internet latency need more testing. Save into a separate slot.

## Troubleshooting

- **An item stayed equipped after loading.** Check the shared backpack counter. At 80/80, for example, a belt has nowhere to go. The host checks whether the item fits and Player 2 gets the original inventory flash when the backpack refuses it. Free a slot, select the wearer and try again. Wait for the change to finish and check the item is in the backpack before Player 1 saves. Loading a save ends the connection. In Test on One PC, the host's test saves last only until the test closes.
- **Cannot switch or no available character.** Focus the Player 2 window, close local screens and cancel any targeting cursor. Have Player 1 select just one character. Choose another active, living, controllable member in the same area.
- **Space attacks or shows an enemy message.** Close both games and launch both from the updated folder. Older builds assigned an attack to Space. The updated build uses Space for tactical pause. During menus, dialogue, loading and cutscenes, wait for normal play to resume.

- **No saves.** Check `Documents\BioWare\Dragon Age\Characters\<character>\Saves\<slot>` for a PC .das file under 64 MiB. The host lists saves newest first.
- **Game files missing.** Set `$env:PARAGON_GAME = 'E:\Games\Dragon Age Origins'` in PowerShell, replacing the example with your installation folder, then start the launcher in that shell.
- **Connection failed.** Check that both players have the same build and that the host is still running. Paste the entire current invite and keep both launchers open. Only one guest can join. A network that blocks the relay or UDP may delay or prevent a connection. Leave port 39772 closed to the public internet.
- **Optional private network.** The previous Tailscale mode is available with `companion-host.exe --tailscale`. Use the matching `DAO2:` invitation on the same private network. The regular Host Game option uses `DAO3:`.
- **The guest fails to load.** Check both builds and DLC, then start a fresh session in a quiet area. If the two-window test is slow, running twice on one PC may exceed the available graphics memory.
- **Separate launchers on one PC.** For a manual loopback test use `.\companion-host.exe --local` and paste its code into `companion-join.exe`. This mode uses the host's actual profile. Use `--pair` for disposable saves.

## Build from this checkout

Follow the prerequisites in `dev/BUILD.md`. In PowerShell from the repository root run

```powershell
.\tools\build.ps1 build --release --locked --features paragon/coop -p paragon -p paragon-coop
.\tools\build.ps1 build --release --locked --features internet -p paragon-coop --bins
.\tools\build.ps1 test --locked --features internet -p paragon-coop
.\tools\build.ps1 test --locked --lib -p paragon-engine --features coop coop::
```

Build the internet launchers last. Place the three release EXEs and `tools\Test two games.cmd` together. The game runs solo when opened directly. The co-op build does not enable the separate Bevy remote control feature.
