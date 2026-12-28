import { DurableObject } from "cloudflare:workers";
import { Directory, handle } from "./directory.mjs";

export class LobbyDirectory extends DurableObject {
    constructor(ctx, env) {
        super(ctx, env);
        this.directory = new Directory(ctx.storage);
    }
    list() {
        return this.directory.list();
    }
    update(client, lease) {
        return this.directory.update(client, lease);
    }
    alarm() {
        return this.directory.alarm();
    }
}

export default {
    fetch(request, env) {
        const client = request.headers.get("CF-Connecting-IP") ?? "unknown";
        return handle(request, env.LOBBIES.getByName("v1"), client);
    }
};
