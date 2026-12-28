# Paragon lobby directory

The in-game browser reads a short list of public iroh endpoints. Keep game
traffic, character data, save files, join credentials and lobby passwords out of
this service. A listing is a discovery hint. The host still controls admission.

## Local smoke test

From the repository root, run these commands with Node.js 22 or later. The
second command starts the loopback server and keeps it running until Ctrl+C.

```sh
node --test tools/lobby-directory/directory.test.mjs
node tools/lobby-directory/local.mjs
```

The server listens only on `http://127.0.0.1:39774/v1/lobbies`. It uses the
same handler as the Worker and keeps its records in memory.

## Hosting

Run `wrangler deploy` in this directory from an authenticated Cloudflare
account. The configuration creates a [SQLite-backed Durable Object](https://developers.cloudflare.com/durable-objects/api/sqlite-storage-api/)
called `LobbyDirectory`. All requests go to one instance, named `v1`. Both
players must use the same deployment. Use HTTPS for the public endpoint.
Copy `paragon-lobby.example.json` to `paragon-lobby.json` beside the two
Windows launchers and set `directory_url` to the deployed HTTPS origin.
Omit the path. Git ignores the working file. A blank value selects LAN only.
You can change directories without recompiling. Reopen the lobby and refresh
the list on the guest after changing the file.
Review the account's [usage limits](https://developers.cloudflare.com/durable-objects/platform/pricing/)
before making the address widely available.

## API

- `GET /v1/lobbies` returns a JSON array with up to 128 public IDs. Each ID
  encodes the relay index and public endpoint key as 44 base64url characters.
- `POST /v1/lobbies` takes an `application/json` body up to 512 bytes, with
  exactly three fields. Use the same `id`, a separate random 32-byte `owner`
  token encoded as 64 lowercase hex characters, and a boolean `open`.
  Send `true` every 18 seconds while open and `false` when the room closes or
  fills. Success returns HTTP 200 and `{}`.
- Renewals and removal require the same owner. The directory stores the ID,
  owner digest and expiry time. It omits expired IDs from reads after 60 seconds
  and uses a [storage alarm](https://developers.cloudflare.com/durable-objects/api/alarms/)
  to clean up even when nobody is browsing.
- A different owner receives HTTP 403. The best-effort limit is 24 valid write
  requests per client IP per minute in the running instance. Excess traffic
  receives 429. A full directory returns 503 for new rooms.
