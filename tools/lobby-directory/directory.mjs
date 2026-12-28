const TTL = 60_000;
const ROOM_LIMIT = 128;
const MAX_BODY = 512;

function reply(status, body = {}) {
    return Response.json(body, { status, headers: { "Cache-Control": "no-store" } });
}

async function readLease(request) {
    if (!request.body || Number(request.headers.get("content-length")) > MAX_BODY) return 413;
    const bytes = new Uint8Array(MAX_BODY);
    const reader = request.body.getReader();
    let length = 0;
    while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        if (length + value.length > MAX_BODY) {
            await reader.cancel();
            return 413;
        }
        bytes.set(value, length);
        length += value.length;
    }
    const body = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes.subarray(0, length)));
    if (!body || Object.keys(body).length !== 3 ||
        typeof body.id !== "string" || !/^[A-Za-z0-9_-]{44}$/.test(body.id) ||
        typeof body.owner !== "string" || !/^[a-f0-9]{64}$/.test(body.owner) ||
        typeof body.open !== "boolean") return 400;

    // Discard the random lease credential at the edge, before calling the Durable Object.
    const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(body.owner));
    const hash = Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2, "0")).join("");
    return { id: body.id, hash, open: body.open };
}

export async function handle(request, directory, client) {
    const url = new URL(request.url);
    if (url.pathname !== "/v1/lobbies" || url.search) return reply(404);
    if (request.method === "GET") return reply(200, await directory.list());
    if (request.method !== "POST") return reply(405);
    if (!/^application\/json(?:\s*;.*)?$/i.test(request.headers.get("content-type") ?? "")) return reply(415);
    const lease = await readLease(request).catch(() => 400);
    if (typeof lease === "number") return reply(lease);
    return reply(await directory.update(client, lease));
}

// Each operation reads, checks and writes the bounded record synchronously. An
// awaited request cannot race a second owner into the middle of a lease change.
export class Directory {
    constructor(storage, clock = Date.now) {
        this.storage = storage;
        this.clock = clock;
        this.clients = new Map();
    }

    // Best-effort per-source limit, intentionally ephemeral across cold starts.
    permit(client, now) {
        for (const [key, window] of this.clients) {
            if (window.until > now) break;
            this.clients.delete(key);
        }
        if (!this.clients.has(client)) {
            if (this.clients.size >= 4096) return false;
            this.clients.set(client, { until: now + TTL, count: 0 });
        }
        return ++this.clients.get(client).count <= 24;
    }

    active(now) {
        const rows = this.storage.kv.get("rooms") ?? [];
        return rows.filter(row => row.expires > now);
    }

    list() {
        return this.active(this.clock()).map(row => row.id);
    }

    async update(client, { id, hash, open }) {
        const now = this.clock();
        if (!this.permit(client, now)) return 429;
        const rooms = this.active(now);
        const index = rooms.findIndex(row => row.id === id);
        if (index >= 0 && rooms[index].hash !== hash) return 403;
        if (!open && index < 0) return 200;
        if (open && index < 0 && rooms.length >= ROOM_LIMIT) return 503;

        const first = rooms.length === 0;
        if (open) {
            const row = { id, hash, expires: now + TTL };
            if (index === -1) rooms.push(row);
            else rooms[index] = row;
        } else {
            rooms.splice(index, 1);
        }
        if (rooms.length) this.storage.kv.put("rooms", rooms);
        else this.storage.kv.delete("rooms");
        // Renewals can only postpone expiry. Leave the earlier alarm in place.
        if (first) await this.storage.setAlarm(now + TTL);
        return 200;
    }

    async alarm() {
        const rooms = this.active(this.clock());
        if (!rooms.length) {
            this.storage.kv.delete("rooms");
            return;
        }
        this.storage.kv.put("rooms", rooms);
        await this.storage.setAlarm(Math.min(...rooms.map(room => room.expires)));
    }
}
