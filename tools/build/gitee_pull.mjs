// Gitee Go's built-in Node runner needs no package install or Docker Hub access.
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { setTimeout as sleep } from "node:timers/promises";

const repo = "fsfgrafb/szut-link";
const version = process.argv[2];
const manifest = readFileSync("Cargo.toml", "utf8");
const pkg = manifest.split(/^\[package\]\s*$/m)[1]?.split(/^\[/m)[0] ?? "";
if (!/^\d+\.\d+\.\d+$/.test(version) || pkg.match(/^version\s*=\s*"([^"]+)"/m)?.[1] !== version) {
    throw new Error("LINK_VERSION must match the stable Cargo.toml version");
}
const tag = "v" + version;
const base = "https://github.com/" + repo + "/releases";
const source = base + "/download/" + tag + "/";
const mirror = source.replace("github.com", "gitee.com");
const names = ["szut-link-gui.exe", "szut-link.exe", "szut-link-server.exe", "release.sig",
    "szut-link_" + version + "_amd64.deb", "szut-link-server_" + version + "_amd64.deb"];

async function get(url, { redirect } = {}) {
    for (let attempt = 1; ; attempt++) {
        try {
            const response = await fetch(url, {
                headers: { "User-Agent": "SZUT-Link-release" },
                signal: AbortSignal.timeout(60000),
            });
            if (!response.ok || redirect) {
                await response.body?.cancel();
                if (response.ok) return response.url;
                throw Object.assign(new Error("HTTP " + response.status), { status: response.status });
            }
            const data = Buffer.from(await response.arrayBuffer());
            if (!data.length) throw new Error("Empty response");
            return data;
        } catch (err) {
            console.warn(url, err.cause?.code ?? err.message);
            if (attempt === 3 || [403, 429].includes(err.status)) throw err;
            await sleep(1000 * 2 ** attempt);
        }
    }
}

async function releaseInfo() {
    try {
        const json = await get("https://api.github.com/repos/" + repo + "/releases/tags/" + tag);
        return JSON.parse(json.toString());
    } catch {
        // Shared runners can exhaust GitHub's anonymous REST quota.
        console.log("Checking GitHub's public release page");
        if (await get(base + "/latest", { redirect: true }) !== base + "/tag/" + tag)
            throw new Error("Unexpected latest GitHub release");
        const html = (await get(base + "/expanded_assets/" + tag)).toString();
        const assets = html.split(' href="/' + repo + '/releases/download/' + tag + '/').slice(1)
            .map(entry => ({ name: entry.split('"')[0], digest: entry.match(/>(sha256:[0-9a-f]{64})</)?.[1] }));
        const body = names.filter(n => n !== "release.sig").map(n => "[" + n + "](" + mirror + n + ")").join("\n\n");
        return { tag_name: tag, assets, body };
    }
}

const release = await releaseInfo();
if (release.tag_name !== tag || release.draft || release.prerelease ||
    release.assets.length !== names.length || !names.every(n => release.assets.some(a => a.name === n)))
    throw new Error("Unexpected GitHub release or attachment list");

// Obtain the redirect once per file. Reusing it keeps retries off the GitHub API.
async function prepare({ name, size, digest, id }) {
    if (!/^sha256:[0-9a-f]{64}$/.test(digest)) throw new Error("Invalid digest for " + name);
    for (let attempt = 1; ; attempt++) {
        try {
            const url = attempt % 2 || !Number.isSafeInteger(id) ? source + name
                : "https://api.github.com/repos/" + repo + "/releases/assets/" + id;
            const res = await fetch(url, {
                headers: { Range: "bytes=0-0", Accept: "application/octet-stream" },
                signal: AbortSignal.timeout(30000),
            });
            await res.body?.cancel();
            const total = Number(res.headers.get("content-range")?.match(/^bytes 0-0\/(\d+)$/)?.[1]);
            if (res.status !== 206 || !(total > 0 && total <= 64 * 1024 * 1024) ||
                (size != null && size !== total)) throw new Error("Invalid range, HTTP " + res.status);
            console.log("Downloading", name, total);
            return { name, digest, url: res.url, data: Buffer.alloc(total) };
        } catch (err) {
            console.warn(name, err.cause?.code ?? err.message);
            if (attempt >= 8) throw new Error("Could not resolve " + name);
            await sleep(attempt * 1000);
        }
    }
}

// Keep bytes already read. Time out a stalled connection, not an active download.
async function part({ name, url, data }, start, end) {
    let offset = start;
    let failures = 0;
    while (offset <= end) {
        const from = offset;
        const controller = new AbortController();
        const timer = setTimeout(() => controller.abort(), 45000);
        try {
            const res = await fetch(url, {
                headers: { Range: "bytes=" + from + "-" + end },
                signal: controller.signal,
            });
            const expected = "bytes " + from + "-" + end + "/" + data.length;
            if (res.status !== 206 || res.headers.get("content-range") !== expected)
                throw new Error("Invalid range, HTTP " + res.status);
            for await (const chunk of res.body) {
                timer.refresh();
                if (offset + chunk.length > end + 1) throw new Error("Oversized response");
                data.set(chunk, offset);
                offset += chunk.length;
            }
            if (offset <= end) throw new Error("Short read");
        } catch (err) {
            controller.abort();
            failures = offset === from ? failures + 1 : 0;
            console.warn("Resume", name, offset, err.cause?.code ?? err.message);
            if (failures >= 8) throw new Error("Download stalled: " + name);
            await sleep(1000 * failures);
        } finally {
            clearTimeout(timer);
        }
    }
}

const files = await Promise.all(release.assets.map(prepare));
const block = 1024 * 1024;
const queue = [];
for (const file of files) {
    for (let i = 0; i < file.data.length; i += block)
        queue.push([file, i, Math.min(i + block, file.data.length) - 1]);
}
const total = queue.length;
let done = 0;
async function worker() {
    while (queue.length) {
        await part(...queue.shift());
        console.log("Completed", ++done, "/", total);
    }
}
await Promise.all(Array.from({ length: 8 }, worker));
for (const { name, data, digest } of files) {
    if ("sha256:" + createHash("sha256").update(data).digest("hex") !== digest)
        throw new Error("SHA-256 mismatch for " + name);
    console.log("Verified", name, data.length);
}
mkdirSync("dist", { recursive: true });
mkdirSync("dist/gitee");
for (const { name, data } of files) writeFileSync("dist/gitee/" + name, data);
writeFileSync("dist/gitee/notes.md", release.body.replaceAll(source, mirror));
