import { test } from "node:test";
import assert from "node:assert/strict";
import { once } from "node:events";
import { Directory, handle } from "./directory.mjs";
import { start } from "./local.mjs";

const endpoint = "http://127.0.0.1:39774/v1/lobbies";
const lease = { id: "-_".repeat(22), owner: "af".repeat(32), open: true };
const post = (body, type = "application/json") => ({
    method: "POST",
    headers: { "Content-Type": type },
    body: typeof body === "string" ? body : JSON.stringify(body),
});

function fixture() {
    let now = 0;
    let stored;
    let next;
    const storage = {
        kv: {
            get: () => structuredClone(stored),
            put: (_, value) => { stored = structuredClone(value); },
            delete: () => { stored = undefined; },
        },
        setAlarm(at) { next = at; },
    };
    const directory = new Directory(storage, () => now);
    return {
        directory,
        set: time => { now = time; },
        next: () => next,
        data: () => stored,
        send: (options, client = "source") => handle(new Request(endpoint, options), directory, client),
    };
}

test("the actual loopback server grants, renews and removes one listing", async t => {
    const server = start(0);
    await once(server, "listening");
    t.after(() => server.close());
    const url = "http://127.0.0.1:" + server.address().port + "/v1/lobbies";
    assert.deepEqual(await (await fetch(url)).json(), []);
    for (let i = 0; i < 2; i++) {
        const response = await fetch(url, post(lease));
        assert.equal(response.status, 200);
        assert.deepEqual(await response.json(), {});
    }
    const listing = await fetch(url);
    assert.equal(listing.headers.get("cache-control"), "no-store");
    assert.equal(listing.headers.get("access-control-allow-origin"), null);
    assert.deepEqual(await listing.json(), [lease.id]);
    assert.equal((await fetch(url, post({ ...lease, open: false }))).status, 200);
    assert.deepEqual(await (await fetch(url)).json(), []);
});

test("a second owner cannot replace, close or extend an active listing", async () => {
    const f = fixture();
    const attempts = await Promise.all(["a", "b"].map(c => f.send(post({ ...lease, owner: c.repeat(64) }))));
    assert.deepEqual(attempts.map(r => r.status).sort(), [200, 403]);
    const losingOwner = (attempts[0].status === 403 ? "a" : "b").repeat(64);
    assert.equal(f.data().length, 1);
    assert.deepEqual(Object.keys(f.data()[0]).sort(), ["expires", "hash", "id"]);
    assert.match(f.data()[0].hash, /^[0-9a-f]{64}$/);
    assert.doesNotMatch(f.data()[0].hash, /^(a|b){64}$/);
    f.set(30_000);
    for (const open of [false, true]) {
        const denied = await f.send(post({ ...lease, owner: losingOwner, open }));
        assert.equal(denied.status, 403);
        assert.deepEqual(await denied.json(), {});
    }
    assert.deepEqual(await (await f.send()).json(), [lease.id]);
    f.set(60_000);
    assert.deepEqual(await (await f.send()).json(), []);
});

test("renewals move expiry and alarm cleanup includes quiet lobbies", async () => {
    const f = fixture();
    await f.send(post(lease));
    await f.send(post({ ...lease, id: "Z".repeat(44) }));
    f.set(18_000);
    await f.send(post(lease));
    assert.equal(f.next(), 60_000);
    f.set(60_000);
    assert.deepEqual(f.directory.list(), [lease.id]);
    await f.directory.alarm();
    assert.equal(f.data().length, 1);
    assert.equal(f.next(), 78_000);
    f.set(78_000);
    await f.directory.alarm();
    assert.equal(f.data(), undefined);
    assert.deepEqual(f.directory.list(), []);
});

test("malformed requests, arbitrary metadata, oversized streams and CORS are rejected", async () => {
    const f = fixture();
    for (const body of ["{", "null", [], { ...lease, id: "A".repeat(45) },
        { ...lease, id: "/".repeat(44) }, { ...lease, owner: "G".repeat(64) },
        { ...lease, owner: "0".repeat(63) }, { ...lease, open: 1 }, { ...lease, name: "extra" }]) {
        assert.equal((await f.send(post(body))).status, 400);
    }
    assert.equal((await f.send(post("A".repeat(513)))).status, 413);
    assert.equal((await f.send(post(lease, "text/plain"))).status, 415);
    assert.equal((await f.send({ method: "OPTIONS" })).status, 405);
    assert.equal((await handle(new Request(endpoint + "?list"), f.directory, "a")).status, 404);
    assert.deepEqual(f.directory.list(), []);
});

test("128 active rooms leave space for renewals and closes, never extra rooms", async () => {
    const f = fixture();
    const room = i => ({ ...lease, id: String(i).padStart(44, "a") });
    for (let i = 0; i < 128; i++) {
        assert.equal((await f.send(post(room(i)), String(i))).status, 200);
    }
    assert.equal((await f.send(post(lease))).status, 503);
    assert.equal(f.directory.list().length, 128);
    assert.equal((await f.send(post(room(32)))).status, 200);
    assert.equal((await f.send(post({ ...room(0), open: false }))).status, 200);
    assert.equal((await f.send(post(lease))).status, 200);
    assert.equal(f.directory.list().length, 128);
});

test("write budgets are per client, reset after a minute and leave reads available", async () => {
    const f = fixture();
    for (let i = 0; i < 24; i++) assert.equal((await f.send(post(lease))).status, 200);
    assert.equal((await f.send(post(lease))).status, 429);
    assert.equal((await f.send(post(lease), "other")).status, 200);
    assert.equal((await f.send()).status, 200);
    f.set(60_000);
    assert.equal((await f.send(post(lease))).status, 200);
});
