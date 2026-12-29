# Native companion co-op

**One host and up to three guests** can play the host’s Dragon Age: Origins campaign. Each player has their own camera and HUD and uses a mouse and keyboard. You share the existing party. For four players, load a save with four living, controllable party members in the same area.

This build is experimental. Back up the campaign and save progress in a separate slot. Only approve people you trust. Each guest receives a copy of the selected save and later checkpoints, including character and campaign data, which they can retain.

## Open or join a lobby

Everyone needs a matching co-op build, a local installation and the DLC used by the save. This build uses protocol 9. Games and helpers from earlier protocols cannot join. Keep the game, both helpers and `paragon-lobby.json` in the same folder. Update all three executables together and restart on every machine. Disable custom overrides and Paragon mods.

- On Windows, run `$env:PARAGON_NO_MODS = '1'` in PowerShell, then start `.\paragon.exe` alongside `companion-host.exe` and `companion-join.exe`.
- On macOS, run `PARAGON_NO_MODS=1 ./paragon` from the directory containing `companion-host` and `companion-join`. Use **⌘Q** to quit the guest window.

1. **Host** — Open **Multiplayer → Host Game**, select a save and choose **Open Lobby**. This uses your real campaign. Once the area loads, share the lobby name from the banner. **LAN** means only local discovery is active.
2. **Guests** — Open **Multiplayer → Find Game**, search for the name or number, select the lobby and choose **Request to Join**. Send requests one at a time.
3. **Host** — Compare the four digits with the guest. During exploration or combat, press **Ctrl+Y** to approve or **Ctrl+N** to decline. Requests expire after about 40 seconds.
4. **Guests** — Wait for the normal loading screen. Hosting and joining both keep the current game window open. The guest loads a temporary copy of the campaign. The networking helpers run in the background.

The host waits for the first guest to load. Later guests can join while the group plays. A full lobby disappears from the browser and reopens when a guest leaves. To reconnect, refresh the list and request approval again.

## Share the party

Player 1’s selection takes priority. Each guest can control one or more available party members, including the hero. A guest cannot take a character from another guest. To free a character, select someone else or remove that character from your group. If someone sees **Waiting for a companion**, have each player select just one character.

Right-click the ground to see a destination marker and send your group into formation. Right-click a hostile for a group attack. The lead character handles conversations, abilities, inventory and other interactions. Guests can equip items, edit the quickbar and level up their lead character. The backpack is shared. Some changes refresh the guests’ saves and close their menus.

### NPC conversations

Right-click an NPC to start a conversation. Each game plays the current line or in-engine cut from its installed files, including its camera and voice. Everyone can see the NPC’s text and available replies. **The player who started the conversation chooses the answer.** Other players can click a visible reply to suggest it. The dialogue shows each player’s suggestion. Suggestions never advance the conversation.

Guests can click a reply or press **1–0** for the first ten choices. A guest who is speaking can press **Space** to advance when the game allows it. Close any open guest menus to see the conversation. Player 1 handles forced and story conversations and takes over if the speaker disconnects.

### Guest controls

| Input | Action |
| --- | --- |
| W A S D | Move the group relative to your camera |
| Right-click | Move, attack or interact |
| Q / E or drag with the right mouse button | Rotate the camera |
| Up / Down, mouse wheel, numpad + or the minus key | Tilt or zoom |
| Tab | Cycle available party members |
| F1–F4, portrait or character click | Select one party member |
| Left-drag | Select characters whose feet fall inside the box |
| Shift + left-drag | Add characters to the group |
| Shift + click or Shift + F1–F4 | Add or remove one character |
| Ctrl+A, = or party selection button | Select all available characters, then press again to keep only the lead |
| Space during exploration or combat | Toggle tactical pause for everyone |
| 1–0, quickbar or ability book | Use a spell, talent, sustained mode or usable item |
| Left-click while aiming | Choose a valid character, portrait or ground point |
| Alt + shortcut or quickbar click | Target yourself when allowed |
| T | Cycle detected enemies within 25 m |
| / | Switch weapon sets |
| P / K | Open talents or spells / skills |
| M / J | Open the area map / journal |
| C / I | Open character records / inventory |
| Esc | Cancel aiming, go back or open your menu |

During tactical pause you can still select characters, aim and issue orders. Only the host can dismiss the host’s pause menu. A guest’s menu stops that guest’s movement input and leaves everyone else playing.

## Leave or end a session

- **Guests** can use **Esc → Return to the main menu** to leave and restore their own profile. **Quit to desktop**, the window close button and **Alt+F4** close the guest game. Other players can continue.
- **Player 1** can press **Ctrl+Shift+F12** to end co-op and keep playing solo. Returning to the title, loading another save or quitting also closes the lobby.
- When the host disconnects, guests see **Session ended** for four seconds. Guests who joined from the menu return to the title. Standalone guests close automatically.

## Try two windows on one PC

Choose **Multiplayer → Test on One PC → Start Test**. This test opens two game windows using temporary profiles and the newest save. Only the focused window receives keyboard input. The second game is muted. Quit Player 1 to finish. Test progress is discarded.

To use the second newest save, run `.\companion-host.exe --pair 2` in the folder containing the executables. Replace 2 with any positive save index.

## What syncs

Everyone runs the same client update for animation, visibility, camera and interface. The host checks each player’s orders and resolves movement, combat, AI and campaign scripts once. Each game plays the resulting actions locally and uses updates about nearby characters and objects to correct its view. Area changes and changes to active party membership send a new checkpoint. If scenery, doors or creatures differ, Player 1 can press **Ctrl+Shift+F11** during play to refresh all guests. Expect a loading screen.

The host sends hit reactions, damage indicators, floating text, weapon trails and supported spell effects to the other players. Each game renders them locally. Guests also receive quest, approval, item, money and level-up notices. Some lasting ground effects, objects spawned by scripts, prerecorded movies and scenes that start during area loading can still differ between players.

Use Player 1 for party composition, loot, merchants, gifts, crafting, repairs, item destruction, travel, saving and loading. Some quest and inventory changes require a checkpoint. See [Co-op networking](COMPANION_COOP_NETWORKING.md) for the architecture, its limitations and why the game keeps one authoritative campaign.

## Troubleshooting

- **No lobby found.** Match builds, wait for the host to finish loading, clear the search and refresh. Check for a full lobby or a pending request. LAN discovery uses UDP 39773 and direct LAN connections use UDP 39775. Keep TCP 39772 closed to the public internet.
- **Joining fails.** Check the installation, build and DLC on every PC. Choose **Try Again** if offered. Try a save in a quiet area. Set `$env:PARAGON_GAME = 'E:\Games\Dragon Age Origins'` to your installation path if the game files cannot be found.
- **No saves.** Check `Documents\BioWare\Dragon Age\Characters\<character>\Saves\<slot>` for a PC `.das` file under 64 MiB.
- **An item stays equipped.** Free a slot in the shared backpack, select the wearer and try again. Wait for the refresh before saving.
- **Slow loading or crashes.** Try a lower resolution in **Options → Video**, especially with two windows. Windows crash reports for Rust panics are in `%LOCALAPPDATA%\Paragon\CrashReports`. A driver reset or external shutdown may leave no report.

If the saved width exceeds 1920 or height exceeds 1080, the Windows co-op build starts in a window fitted to 1280×720 with scene multisampling disabled. This conserves graphics memory even in solo play and leaves `DragonAge.ini` intact. An explicit `PARAGON_SIZE` such as `1920,1080` bypasses both adjustments.

## Lobby configuration and privacy

Use the same HTTPS `directory_url` in each copy of `paragon-lobby.json`. A missing file or empty address enables LAN discovery only. `PARAGON_LOBBY_DIRECTORY` overrides the file. Reopen the lobby after editing it. Anyone with the ZIP can read this address, so keep credentials out of it.

The directory lists temporary public endpoint IDs and receives ordinary request metadata such as IP addresses. Lobby names come from those IDs. The directory receives no save names, campaign data or game credentials. Internet sessions use [iroh](https://docs.iroh.computer/concepts/nat-traversal) for encrypted connections. Peers can learn each other’s IP addresses and [relays can see connection metadata](https://docs.iroh.computer/about/faq). The [public relay service](https://docs.iroh.computer/add-a-relay) is intended for development and testing. Network restrictions and rate limits may delay or prevent a connection. The executables are unsigned.

For private invitations, run the standalone helpers. Use `companion-host.exe --tailscale` and a `DAO2:` invitation on the same private network, or use the default internet mode with a `DAO3:` invitation. `--local` uses loopback and the host’s real profile. Use `--pair` for disposable saves.

## Build from this checkout

Follow [the build prerequisites](../dev/BUILD.md). From the repository root in PowerShell, run

```powershell
.\tools\build.ps1 build --release --locked --features paragon/coop -p paragon -p paragon-coop
.\tools\build.ps1 build --release --locked --features internet -p paragon-coop --bins
.\tools\build.ps1 test --locked --features internet -p paragon-coop
.\tools\build.ps1 test --locked --lib -p paragon-engine --features coop coop::
```

On macOS, build the game and matching helpers together from the repository root.

```sh
cargo build --release --locked -p paragon -p paragon-coop --features paragon/coop,paragon-coop/internet
```

For a Windows package, build the internet helpers last. Place the three release executables and `tools\Test two games.cmd` together. Copy `tools/lobby-directory/paragon-lobby.example.json` alongside them as `paragon-lobby.json` and set your directory origin. See [Worker setup](../tools/lobby-directory/README.md).
