// Node 22+ · node tools/test_coop_loopback.mjs
// Run against the local lobby example with the same PARAGON_COOP_TOKEN in this shell.
// No game, tunnel, external service, or npm package is involved.
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import test from 'node:test';

const origin = 'http://127.0.0.1:39771';
const token = process.env.PARAGON_COOP_TOKEN;
const peers = [];

// Keep all messages, including ones received while testing a second guest. A
// late listener must not hide a pre-auth frame or a missing ACK constraint.
function connect() {
    const ws = new WebSocket(origin.replace('http:', 'ws:') + '/ws');
    const peer = { ws, messages: [], frames: [], errors: [], closed: false };
    peers.push(peer);
    ws.binaryType = 'arraybuffer';
    ws.onmessage = ({ data }) => {
        if (typeof data !== 'string') {
            peer.frames.push(new Uint8Array(data));
            return;
        }
        try {
            if (data.includes(token)) peer.errors.push('Invite key echoed by server');
            peer.messages.push(JSON.parse(data));
        } catch {
            peer.errors.push('Invalid JSON response');
        }
    };
    ws.onerror = () => peer.errors.push('WebSocket failure. Check the local lobby example.');
    ws.onclose = () => { peer.closed = true; };
    return peer;
}

async function wait(peer, predicate, description) {
    const deadline = performance.now() + 5000;
    for (;;) {
        assert.equal(peer.errors.length, 0, peer.errors[0]);
        if (predicate()) return;
        assert.ok(!peer.closed, 'Socket closed before ' + description);
        assert.ok(performance.now() < deadline, 'Timed out waiting for ' + description);
        await delay(10);
    }
}

async function reject(hello, busy = false) {
    const peer = connect();
    // A busy server can refuse the new socket immediately on upgrade.
    await wait(peer, () => peer.ws.readyState === WebSocket.OPEN || (busy && peer.closed), 'upgrade');
    if (!busy) {
        await delay(200);
        assert.equal(peer.messages.length + peer.frames.length, 0, 'Message before login');
    }
    if (peer.ws.readyState === WebSocket.OPEN) peer.ws.send(JSON.stringify(hello));
    await wait(peer, () => peer.closed, 'rejection');
    assert.equal(peer.frames.length, 0, 'Video sent to rejected guest');
    assert.equal(peer.messages.length, 1, 'Expected one rejection');
    const [error] = peer.messages;
    assert.ok(typeof error.error === 'string' && error.error.length > 0);
    assert.deepEqual(Object.keys(error), ['error'], 'Unexpected data on rejected connection');
}

async function login() {
    const peer = connect();
    await wait(peer, () => peer.ws.readyState === WebSocket.OPEN, 'upgrade');
    await delay(200);
    assert.equal(peer.messages.length + peer.frames.length, 0, 'Message before login');
    peer.ws.send(JSON.stringify({ token }));
    await wait(peer, () => peer.messages.length > 0, 'initial status');
    assert.equal(peer.messages[0].state, 'waiting');
    assert.equal(peer.frames.length, 0, 'Video before the lobby starts');
    return peer;
}

async function leave(peer) {
    peer.ws.close(1000);
    await wait(peer, () => peer.closed, 'clean disconnect');
}

function input(peer, seq) {
    peer.ws.send(JSON.stringify({
        seq, x: 0.25, y: 0.5, yaw: -0.5, zoom: 7, attack: false, next: false, ability: false,
    }));
}

test('loopback lobby only streams to one authenticated guest and honors ACKs', async t => {
    assert.ok(/^[a-f0-9]{64}$/.test(token ?? ''), 'Set the lobby PARAGON_COOP_TOKEN before running');
    t.after(() => {
        for (const { ws } of peers) ws.close();
    });
    const page = await fetch(origin + '/', { redirect: 'error', signal: AbortSignal.timeout(5000) });
    assert.equal(page.status, 200);
    const html = await page.text();
    assert.ok(html.includes('<canvas'), 'Expected the companion page');
    assert.ok(!html.includes(token), 'Secret present in public HTML');

    await reject({});
    await reject({ token: (token[0] === '0' ? '1' : '0') + token.slice(1) });
    const guest = await login();
    await reject({ token }, true);
    input(guest, 1);
    await wait(guest, () => guest.messages.some(m => m.state === 'playing'), 'companion');
    const playing = guest.messages.find(m => m.state === 'playing');
    assert.equal(playing.name, 'Companion');
    assert.equal(playing.health, 75);

    await wait(guest, () => guest.frames.length > 0, 'first JPEG');
    input(guest, 2);
    await delay(500);
    assert.equal(guest.frames.length, 1, 'More than one unacknowledged frame');
    guest.ws.send('ack');
    input(guest, 3);
    await wait(guest, () => guest.frames.length >= 2, 'JPEG after ACK');
    for (const frame of guest.frames) {
        assert.ok(frame.length > 2 && frame[0] === 0xff && frame[1] === 0xd8, 'Expected JPEG bytes');
    }
    guest.ws.send('ack');
    await leave(guest);
    await leave(await login());
});
