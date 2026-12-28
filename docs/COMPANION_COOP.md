# Native companion co-op

Both players run the same Windows x64 build of **paragon.exe**. Each PC renders its own world, HUD and camera from a local installation of Dragon Age: Origins. Player 1 hosts the campaign. Player 2 can select and command multiple available party members together, including the hero. This is an experimental engine fork.

## Start from the game

Open **paragon.exe** and choose **Multiplayer**. The **Host Game** tab opens first. Select a row to see the campaign details on the right, then choose **Open Lobby**. Use **Find Game** to browse sessions or **Test on One PC** to try both players locally. Use the same build on both PCs and keep all three executables together. The game starts the networking helpers in the background. Hosting keeps the current game window open. Joining a friend and testing on one PC launch separate games with temporary profiles.

If DragonAge.ini specifies a width above 1920 or a height above 1080, the Windows co-op build starts in a window that fits within 1600×900, keeps the aspect ratio and turns off scene multisampling. This reduces graphics memory use when a save loads. Menu text keeps its normal smoothing. This startup adjustment leaves DragonAge.ini intact and applies even when playing solo in this build. You can change the video settings in **Options → Video**. The next launch checks the saved size again. Setting `PARAGON_SIZE` explicitly, for example to `1920,1080`, bypasses both adjustments.

## Try both windows on one PC

1. Open the **dist** folder in the checkout, or extract the Windows ZIP into its own folder. Keep all three EXE files together.
2. Choose **Multiplayer → Test on One PC → Start Test**. The launcher copies the latest save into a temporary profile, opens Player 1 and starts a second copy for Player 2. Wait through both loading screens.
3. Click the **Player 2** window. Hold **W** to walk, **Q** to orbit, then press **Tab** to change companions. With two or more companions free, drag a box around them with the left mouse button. Right-click the ground and check that both move on Player 1’s screen. Click the Player 1 window to drive the host.
4. Quit Player 1 to the desktop and let Player 2 and the launcher close automatically. The launcher clears both temporary profiles on normal exit. This local test discards progress, mutes the second game and only uses loopback.

Use a save in a playable area with the hero selected and at least one other living, controllable party member. To try another save, open PowerShell in the folder containing the EXEs and run `.\companion-host.exe --pair 2` for the second newest. Replace 2 with any positive save index. Only the focused game receives keyboard input.

## Two PCs over the internet

Each PC needs the same build, a working installation of Dragon Age: Origins and the DLC used in the save. Run the game once on each PC to set up the local profile. Use matching content and disable custom overrides. If you have Paragon mods installed, start the host with `PARAGON_NO_MODS=1`. No game files are included here.

1. Player 1 chooses **Multiplayer → Host Game**. Back up the campaign and pick a save. The newest saves appear first. Type part of a name to narrow the list, use **Backspace** to edit it or click **Next** and **Previous** to page through results. The campaign section shows the area, level and play time when the save has that information. Choose **Open Lobby** to play on your real profile.
2. The normal loading screen opens in the same window. The lobby appears only once the selected save finishes loading and you enter play. Tell your friend the name on the in-game banner, for example **Raven 4821**. Anyone using the directory can see an open lobby and ask to join. A **LAN** label means that only local discovery is active.
3. Player 2 opens **Multiplayer → Find Game**. Type part of the name or number to filter, or click **Refresh** to search again. Pick the matching name and choose **Request to Join**.
4. Compare the four digits shown on both screens with your friend. Player 1 presses **Ctrl+Y** to approve the matching request or **Ctrl+N** to decline. The prompt expires after about 40 seconds. Only approve someone you trust. After approval, Player 2 receives a save copy in a temporary profile.
5. The lobby is hidden while the second seat is occupied. To reconnect, search for it again when it reopens. Loading another save or closing the host session ends that lobby.

## Pausing and ending a session

- Either player can press **Space** to pause or resume during exploration and combat. You can still select characters, aim and issue orders while tactically paused. No enemy is needed.
- **Esc** opens Player 1's pause menu. Player 2 sees the reason for the pause in the game's own ribbon. Player 1 must close that menu to continue. Player 2's own menu is local.

- **Ctrl+Shift+F12** ends co-op and lets Player 1 continue the campaign solo.
- **Return to the main menu** ends co-op and takes Player 1 to the title screen. **Quit to desktop** closes Player 1's game.

When the session ends, Player 2 sees **Session ended** for four seconds and the guest game closes automatically. The guest profile is temporary. To play together again, choose **Multiplayer** from Player 1's title screen. Each new session starts with a fresh lobby or fresh test profiles.

**Privacy.** Only play with a trusted friend. The guest receives the selected PC save, including character and campaign data, plus refreshed checkpoints. Treat these as copies the other player can retain. The launcher cleans up its own temporary profile on a normal exit. The internet launchers use [iroh](https://docs.iroh.computer/concepts/nat-traversal) to make an encrypted connection. It can start through a relay and switch to a direct link between the two PCs. A peer can learn your IP. [Relays can see connection metadata](https://docs.iroh.computer/about/faq), including addresses and peer IDs. The [public relay service](https://docs.iroh.computer/add-a-relay) is for development and testing. Network restrictions and rate limits may cause delays or prevent a connection. The Cloudflare directory lists temporary public endpoint IDs. Clients derive lobby names from those IDs. No save names, campaign data, local login names or game credentials are sent to the directory. The directory receives ordinary request metadata such as an IP address. Hosts renew listings every 18 seconds and expired listings disappear within a minute of the last successful renewal. The executable files are unsigned.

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

- **Slow after loading.** Try 1600×900 in **Options → Video**. Loading at 4K can exhaust graphics memory even before a friend joins. If the Windows game exits because of a Rust panic, look in `%LOCALAPPDATA%\Paragon\CrashReports` for the local stack trace. A graphics driver reset or external shutdown may leave no report.
- **No saves.** Check `Documents\BioWare\Dragon Age\Characters\<character>\Saves\<slot>` for a PC .das file under 64 MiB. The host lists saves newest first.
- **Game files missing.** Set `$env:PARAGON_GAME = 'E:\Games\Dragon Age Origins'` in PowerShell, replacing the example with your installation folder, then start the launcher in that shell.
- **No lobby found.** Check that both players have the same build and that the host has finished loading. Clear the search and refresh. A full lobby is hidden. The browser also checks the local network via UDP 39773. Direct local connections use UDP 39775. Leave TCP 39772 closed to the public internet.
- **Optional private network.** The previous Tailscale mode is available with `companion-host.exe --tailscale`. Use the matching `DAO2:` invitation on the same private network. Opening the standalone helper programs directly still supports private `DAO3:` invitations.
- **The guest fails to load.** Check both builds and DLC, then start a fresh session in a quiet area. If the two-window test is slow, running twice on one PC may exceed the available graphics memory.
- **Separate launchers on one PC.** For a manual loopback test use `.\companion-host.exe --local` and paste its code into `companion-join.exe`. This mode uses the host's actual profile. Use `--pair` for disposable saves.

## Lobby configuration

Keep `paragon-lobby.json` beside `companion-host.exe` and `companion-join.exe`. The Windows ZIP includes a configured copy. Both players need the same HTTPS origin in `directory_url`. The helpers append the lobby path and read the file each time you open a lobby or refresh the list. Reopen an existing lobby after editing the file.

The file is ignored by Git. Anyone receiving the ZIP can read this address, so keep passwords and tokens out of it. A missing file or an empty `directory_url` enables LAN discovery only. The optional runtime environment variable `PARAGON_LOBBY_DIRECTORY` overrides the file, including for local tests.

## Build from this checkout

Follow the prerequisites in `dev/BUILD.md`. In PowerShell from the repository root run

```powershell
.\tools\build.ps1 build --release --locked --features paragon/coop -p paragon -p paragon-coop
.\tools\build.ps1 build --release --locked --features internet -p paragon-coop --bins
.\tools\build.ps1 test --locked --features internet -p paragon-coop
.\tools\build.ps1 test --locked --lib -p paragon-engine --features coop coop::
```

Build the internet launchers last. Place the three release EXEs and `tools\Test two games.cmd` together. Copy `tools/lobby-directory/paragon-lobby.example.json` alongside them as `paragon-lobby.json` and set `directory_url` to your own directory origin. See [Worker setup](../tools/lobby-directory/README.md) in the source checkout. The game runs solo when opened directly. The co-op build does not enable the separate Bevy remote control feature.
