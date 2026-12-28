import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const runtime = resolve(process.argv[2] ?? join(import.meta.dirname, "../target/desktop-runtime"));
const node = join(runtime, process.platform === "win32" ? "node.exe" : "node");
const host = "127.0.0.1";
const listener = createServer().listen(0, host);
await once(listener, "listening");
const { port } = listener.address();
await new Promise((done) => listener.close(done));
const home = mkdtempSync(join(tmpdir(), "hyperlattice-install-"));
const child = spawn(node, [
  join(runtime, "dist/bin.mjs"), "serve", "--no-browser", "--host", host, "--port", String(port),
], {
  cwd: home,
  stdio: "inherit",
  windowsHide: true,
  env: { ...process.env, NODE_PATH: "", HYPERLATTICE_APP_HOME: home, HYPERLATTICE_APP_TELEMETRY_ENABLED: "false" },
});
const closed = new Promise((done) => child.once("close", done));
try {
  await once(child, "spawn");
  const origin = `http://${host}:${port}`;
  const until = Date.now() + 180000;
  for (;;) {
    if (child.exitCode !== null) throw new Error(`Desktop server exited with code ${child.exitCode}`);
    if (Date.now() >= until) throw new Error("Desktop server did not respond within three minutes");
    const page = await fetch(origin, { signal: AbortSignal.timeout(5000) }).catch(() => null);
    if (page?.ok) {
      const html = await page.text();
      const src = html.match(/<script[^>]+src="([^"]+\.js)"/)?.[1];
      if (!src) throw new Error("Missing client script");
      const asset = new URL(src, origin);
      if (asset.origin !== origin) throw new Error("Expected a local client");
      const script = await fetch(asset, { signal: AbortSignal.timeout(10000) });
      if (!script.ok || !script.headers.get("content-type")?.includes("javascript")) {
        throw new Error("Client script did not load");
      }
      await script.arrayBuffer();
      console.log("Desktop server and web client loaded");
      break;
    }
    await delay(500);
  }
} finally {
  child.kill("SIGKILL");
  await closed;
  rmSync(home, { recursive: true, force: true, maxRetries: 3 });
}
