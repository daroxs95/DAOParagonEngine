// Node 22+ · node tools/test_coop_guest.mjs
// Exercises the embedded page without a browser, a network connection or game files.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

const page = new URL('../crates/paragon-engine/src/coop/guest.html', import.meta.url);
const html = readFileSync(page, 'utf8');
const script = html.split('<script>')[1].split('</script>')[0];
const token = 'a'.repeat(64);
const playing = { state: 'playing', name: 'Companion', health: 75, ability: 'Dodge', message: '' };

function simulate({ protocol = 'https:', hostname = 'guest.invalid', hash = '#' + token } = {}) {
    const location = { protocol, hostname, host: hostname, origin: protocol + '//' + hostname, pathname: '/', hash };
    const history = { replaceState() { location.hash = ''; } };
    const events = {}, ids = {}, clients = [], images = [];
    let time = 0, tick, draws = 0;
    const addEventListener = (name, fn) => { events[name] = fn; };
    const document = { body: {}, hidden: false, addEventListener, getElementById: id => ids[id] };
    document.activeElement = document.body;
    for (const [, id] of html.matchAll(/ id="(\w+)"/g)) {
        ids[id] = {
            style: {},
            setAttribute(name, value) { this[name] = value; },
            focus() { document.activeElement = this; },
            click() { this.onclick(); },
            getContext() { return { clearRect() {}, drawImage() { draws++; } }; },
            closest() { return null; },
            setPointerCapture() {},
        };
    }

    class WebSocket {
        static OPEN = 1;
        readyState = 1;
        bufferedAmount = 0;
        sent = [];
        constructor(url) { this.url = url; clients.push(this); }
        close() { this.readyState = 3; }
        send(data) { this.sent.push(data); }
        receive(data) { this.onmessage({ data: data instanceof Blob ? data : JSON.stringify(data) }); }
        packet() { return JSON.parse(this.sent.shift()); }
    }
    class Image {
        set src(url) { images.push(this); }
    }
    runInNewContext(script, {
        document, window: { addEventListener }, location, history, Blob, URL, WebSocket, Image,
        performance: { now: () => time }, setInterval(fn) { tick = fn; },
    }, { filename: 'guest.html' });
    return {
        events, ids, clients, location,
        step(ms = 50) { time += ms; tick(); },
        key(code, repeat = false) { events.keydown({ code, repeat, target: ids.view, preventDefault() {} }); },
        decode() { images.shift().onload(); return draws; },
    };
}

test('invite stays in memory and connections use only the page host', () => {
    assert.equal(simulate({ protocol: 'http:' }).clients.length, 0);
    assert.equal(simulate({ hash: '#invalid' }).clients.length, 0);
    const { clients, location } = simulate();
    assert.equal(location.hash, '');
    assert.equal(clients[0].url, 'wss://guest.invalid/ws');
    clients[0].onopen();
    assert.deepEqual(clients[0].packet(), { token });

    const local = simulate({ protocol: 'http:', hostname: '127.0.0.1', hash: '' });
    local.ids.invite.value = 'http://127.0.0.1/#' + token;
    local.ids.join.onsubmit({ preventDefault() {} });
    assert.equal(local.ids.invite.value, '');
    assert.equal(local.clients[0].url, 'ws://127.0.0.1/ws');
});

test('pasting another host’s invite sends nothing and manual keys still work', () => {
    const { ids, clients } = simulate({ hash: '' });
    const submit = value => {
        ids.invite.value = value;
        ids.join.onsubmit({ preventDefault() {} });
        assert.equal(ids.invite.value, '');
    };
    for (const prefix of ['https://other.invalid/', 'http://guest.invalid/', 'https://guest.invalid:8443/',
        'https://guest.invalid@other.invalid/', 'not a URL']) {
        submit(prefix + '#' + token);
        assert.equal(clients.length, 0);
        assert.ok(!ids.join.hidden && ids.retry.hidden);
        assert.ok(!ids.detail.textContent.includes(token));
    }
    submit('  ' + token + '  ');
    assert.equal(clients.length, 1);
    clients[0].onopen();
    assert.deepEqual(clients[0].packet(), { token });
});

test('waiting heartbeat, ACK after decode, HUD, normalized controls, pause and blur', () => {
    const { clients: [ws], ids, events, key, step, decode } = simulate();
    ws.onopen();
    ws.packet();
    ws.receive({ ...playing, state: 'waiting' });
    step(250);
    assert.equal(ws.packet().seq, 1);
    ws.receive(playing);
    ws.receive(new Blob(['mock']));
    assert.equal(ws.sent.length, 0);
    assert.equal(decode(), 1);
    assert.equal(ws.sent.shift(), 'ack');
    assert.equal(ids.health.textContent, '75%');
    assert.equal(ids.name.textContent, playing.name);
    assert.equal(ids.skill.textContent, playing.ability);
    assert.equal(ids.hud.hidden, false);

    for (const code of ['KeyW', 'KeyD', 'Space', 'Tab', 'Digit1', 'KeyE']) key(code);
    step();
    const packet = ws.packet();
    assert.equal(packet.seq, 2);
    assert.ok(packet.attack && packet.next && packet.ability);
    assert.ok(packet.yaw < 0 && Math.abs(packet.x - Math.SQRT1_2) < 1e-6);
    assert.equal(packet.y, packet.x);
    key('Space', true);
    step();
    const held = ws.packet();
    assert.ok(!held.attack && !held.next && !held.ability);
    events.blur();
    const neutral = ws.packet();
    assert.ok(neutral.x === 0 && neutral.y === 0);
    ids.guide.click();
    assert.ok(ids.hud.hidden);
    ids.resume.click();
    assert.ok(!ids.hud.hidden);
    ws.receive({ ...playing, state: 'paused' });
    assert.ok(ids.hud.hidden);
});

test('timeout, stale image, retry, rejection and explicit leave', () => {
    const { clients, ids, step, decode } = simulate();
    const first = clients[0];
    first.onopen();
    first.receive(playing);
    first.receive(new Blob(['old']));
    step(13000);
    assert.equal(first.readyState, 3);
    assert.ok(!ids.retry.hidden);
    ids.retry.click();
    const next = clients[1];
    next.onopen();
    assert.deepEqual(next.packet(), { token });
    assert.equal(decode(), 0);
    assert.equal(next.sent.length, 0);
    next.receive({ error: 'busy' });
    assert.equal(ids.detail.textContent, 'busy');
    ids.leave.click();
    assert.ok(!ids.join.hidden && ids.retry.hidden);
});

test('touch movement and drag stop on a stalled view even if status still arrives', () => {
    const { clients: [ws], ids, step, decode } = simulate();
    ws.onopen();
    ws.packet();
    ws.receive(playing);
    ws.receive(new Blob(['mock']));
    decode();
    assert.equal(ws.sent.shift(), 'ack');
    ids.stick.getBoundingClientRect = () => ({ left: 0, top: 0, width: 100, height: 100 });
    ids.stick.onpointerdown({ pointerId: 1, clientX: 50, clientY: 0 });
    ids.view.onpointerdown({ pointerId: 2, clientX: 50, clientY: 100 });
    ids.view.onpointermove({ pointerId: 2, clientX: 70, clientY: 100 });
    step();
    const moving = ws.packet();
    assert.equal(moving.y, 1);
    assert.ok(moving.yaw < 0);
    ws.receive(playing);
    step(1600);
    assert.ok(ids.hud.hidden);
    assert.equal(ws.packet().y, 0);
    ws.receive(new Blob(['new']));
    decode();
    assert.equal(ws.sent.shift(), 'ack');
    assert.ok(!ids.hud.hidden);
    step();
    assert.equal(ws.packet().y, 0);
});
