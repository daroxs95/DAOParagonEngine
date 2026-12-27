# Companion co-op for two PCs

An experimental addition to DAOParagonEngine v0.2.0. The host runs one copy of the game. A friend joins through a browser and takes control of one of the living companions already in the active party. Each player gets a separate view of the same area.

## Start a session on Windows

1. **Back up the host's saves.** The game shares `Documents\BioWare\Dragon Age` with Dragon Age: Origins. Test with a separate save slot. Keep the co-op build in a separate folder from the original game.
2. **Connect both PCs to the same private Tailscale network.** Install [Tailscale](https://tailscale.com/download) on each PC, sign in with separate accounts and make sure the guest can reach the host on TCP 8443. Enable MagicDNS and [HTTPS certificates for Serve](https://tailscale.com/docs/features/tailscale-serve). You do not need a public server or router port forwarding.
3. **Run `companion-host.exe` on the host.** Keep it next to this build's `paragon.exe`. Leave its console open. If Tailscale asks you to enable Serve, complete that setup. Wait for the private HTTPS address. Send the full link, including the part after `#`, privately to your friend. Anyone with access to that network and the link can claim the guest seat.
4. **Load a save with companions.** Select just the hero to leave other characters available. During a solo prologue the guest must wait until someone joins the party.
5. **On the second PC, open the link in a current desktop browser.** If the messaging app removed the fragment, paste the complete link or key in the join screen. The guest doesn't need a second engine process. The host needs an installed copy of Dragon Age: Origins and a Vulkan-capable GPU.
6. **End the session.** The guest can click Leave. The host can press **Ctrl+Shift+F12** in game to close the listener and invalidate the invite while continuing solo. Quitting the host game also ends the session. Start the launcher again for a new invite. Never publish the invite or forward port 39771.

For a one-PC check, run `.\companion-host.exe --local` in PowerShell and open the printed loopback link on that same PC. Local mode requires no Tailscale connection. Opening `paragon.exe` directly without an invite environment variable keeps the server off.

## Guest controls

| Control | Effect |
| --- | --- |
| W A S D | Move relative to the guest camera. Release to stop. |
| Q / E or drag | Orbit the guest camera. |
| Wheel or + / − | Change camera distance between 3 and 14 metres. |
| Space | Attack the nearest detected enemy within 25 metres. |
| 1 | Try the first eligible offensive ability on the companion's current quickbar page against that enemy. Normal costs and availability apply. |
| Tab | Cycle through eligible active companions. |
| Esc | Show controls and stop sending movement. |

Release movement keys after giving a combat order, then press again to move. The guest sees their companion's name, health and available quickbar action. The host window title indicates the assigned companion when the title bar is visible.

## Who controls what

- The host keeps the hero, story decisions, conversations, inventory, menus, pause, area transitions, load and save. No new character is created.
- The guest cannot select the hero or anything selected by the host. If the host selects the guest's character, the guest moves to another eligible companion or waits. Selecting the entire party temporarily takes back all characters.
- The host's simulation applies movement and combat orders. Automatic following and tactics are suspended for the guest's companion. The ownership marker is temporary and leaves saved follow and tactics settings intact.
- Dialogue, pause and loading interrupt guest control. At 450 milliseconds without fresh input, movement goes neutral. A socket disconnect releases the seat. A stalled connection is timed out after about five seconds.

## Limits of this first version

The second camera is rendered by the host as a 960 × 540 image stream capped at 20 frames per second. It sends game video only. Use separate voice chat for conversation. Latency, upload bandwidth and host GPU load affect smoothness. The host still determines which area and some rooms, effects and lighting are active, so stay near each other. The guest has simplified combat controls and cannot independently travel, loot or choose dialogue. No WAN matchmaking, extra party slots or second save file are involved.

## Troubleshooting

- **Game folder missing.** Set `$env:PARAGON_GAME` to the host's installation directory containing `packages\core`, then launch the host from that PowerShell window.
- **No connection.** Check Tailscale on both machines, HTTPS access to the host on port 8443 and that the console is still open. Test `--local` first. The launcher expects the standard Windows installation of Tailscale. If a separate Serve route already uses 8443, leave that route intact and resolve the conflict before hosting.
- **No character or frozen view.** Return to exploration or combat, unpause, select only the hero and check that another living controllable party member is in the same area. Use a fresh invite if the host restarted.
- **Items missing after loading.** Keep the same DLC and add-in settings you normally use with the save. Exit without saving if anything looks wrong.

For example, to point this session at the game on drive E, open PowerShell in the extracted folder and run

```powershell
$env:PARAGON_GAME = 'E:\Games\Dragon Age Origins'
.\companion-host.exe
```

## Check both views before continuing a campaign

1. Use a spare save and have the guest turn their camera with Q or E. Check that the host's camera stays put.
2. Walk a few steps with W and release it. Confirm the companion stops. Press Tab to switch if another companion is free.
3. Have the host select the guest's portrait. Check that the guest switches to another companion or waits. Select the hero again.
4. Pause and resume on the host. Confirm the guest can resume moving. Have the guest leave, then reopen the original private link and rejoin.
5. Press Ctrl+Shift+F12 on the host. Verify that rejoining fails and solo play still works.

## Build from this clone

Install the upstream [Windows prerequisites](../dev/BUILD.md#windows-setup), including Visual Studio C++ Build Tools, CMake, Ninja, vcpkg, Rust and Java. From the repository root in PowerShell, run

```powershell
.\tools\build.ps1 build --release --locked -p paragon -p paragon-coop --features paragon/coop
.\target\release\companion-host.exe
```

The normal single-player build remains the default. The opt-in `coop` feature does not need the separate debugging feature `remote`. There is no guest API for shell commands, file access, changing saves or addressing arbitrary entities. The host listens only on 127.0.0.1. Tailscale Serve supplies the private HTTPS connection and the browser upgrades to a WebSocket. The invite is sent as the first socket message. The server allows one guest and one frame awaiting acknowledgement at a time.

## Developer checks

```powershell
.\tools\build.ps1 test --locked -p paragon-coop
.\tools\build.ps1 test --locked -p paragon-core --features coop --lib
.\tools\build.ps1 test --locked -p paragon-engine --features coop --lib coop::
node tools/test_coop_guest.mjs
```

For the network test, set a disposable 64-character lowercase hex `PARAGON_COOP_TOKEN` in two temporary shells. Launch `cargo run -p paragon-coop --example lobby` in one and `node tools/test_coop_loopback.mjs` in the other. The example uses a generated test pattern. Stop the example and close those shells before starting a game.
