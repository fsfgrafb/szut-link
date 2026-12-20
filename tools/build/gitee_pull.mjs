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

async function get(url, { size, accept, redirect } = {}) {
    for (let attempt = 1; ; attempt++) {
        try {
            const response = await fetch(url, {
                headers: { "User-Agent": "SZUT-Link-release", Accept: accept ?? "*/*" },
                signal: AbortSignal.timeout(60000),
            });
            if (!response.ok || redirect) {
                await response.body?.cancel();
                if (response.ok) return response.url;
                throw Object.assign(new Error("HTTP " + response.status), { status: response.status });
            }
            const data = Buffer.from(await response.arrayBuffer());
            if (!data.length || (size != null && data.length !== size)) throw new Error("Size mismatch");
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

async function download({ name, size, digest, id }) {
    if (!/^sha256:[0-9a-f]{64}$/.test(digest) || (size != null && !(size > 0)))
        throw new Error("Invalid GitHub metadata for " + name);
    const data = await get(source + name, { size }).catch(err => {
        if (!Number.isSafeInteger(id)) throw err;
        return get("https://api.github.com/repos/" + repo + "/releases/assets/" + id,
            { size, accept: "application/octet-stream" });
    });
    if ("sha256:" + createHash("sha256").update(data).digest("hex") !== digest)
        throw new Error("SHA-256 mismatch for " + name);
    console.log("Verified", name, data.length);
    return { name, data };
}

const files = await Promise.all(release.assets.map(download));
mkdirSync("dist", { recursive: true });
mkdirSync("dist/gitee");
for (const { name, data } of files) writeFileSync("dist/gitee/" + name, data);
writeFileSync("dist/gitee/notes.md", release.body.replaceAll(source, mirror));
