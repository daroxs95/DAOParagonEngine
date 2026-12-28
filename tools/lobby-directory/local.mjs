import { createServer } from "node:http";
import { Readable } from "node:stream";
import { pathToFileURL } from "node:url";
import { Directory, handle } from "./directory.mjs";

export function start(port = 39774) {
    let timer;
    const data = new Map();
    const directory = new Directory({
        kv: {
            get: key => structuredClone(data.get(key)),
            put: (key, value) => data.set(key, value),
            delete: key => data.delete(key),
        },
        setAlarm(at) {
            clearTimeout(timer);
            timer = setTimeout(() => directory.alarm(), Math.max(1, at - Date.now()));
            timer.unref();
        },
    });
    const server = createServer({ requestTimeout: 5000 }, async (req, res) => {
        const host = "127.0.0.1:" + server.address().port;
        if (req.headers.host !== host || !req.url.startsWith("/")) {
            res.writeHead(400).end();
            return;
        }
        try {
            const request = new Request("http://" + host + req.url, {
                method: req.method,
                headers: req.headers,
                body: req.method === "POST" ? Readable.toWeb(req) : null,
                duplex: "half",
            });
            const result = await handle(request, directory, req.socket.remoteAddress);
            res.writeHead(result.status, Object.fromEntries(result.headers)).end(await result.text());
        } catch {
            res.writeHead(500).end();
        }
    });
    server.on("close", () => clearTimeout(timer));
    return server.listen(port, "127.0.0.1");
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    start().on("listening", () => console.log("Lobby directory at http://127.0.0.1:39774/v1/lobbies"));
}
