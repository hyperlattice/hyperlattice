// Share the memory budget between the server and web client on small machines.
import { spawn } from "node:child_process";
import { cp, rm } from "node:fs/promises";
import { totalmem } from "node:os";

const compact = totalmem() < 12 * 1024 ** 3;
const checking = process.argv.includes("--typecheck");

const run = (folder, command) =>
  new Promise((resolve, reject) => {
    const task = checking ? "tsc --noEmit" + (compact ? " --singleThreaded" : "") : `vp ${command}`;
    const child = spawn(`pnpm exec ${task}`, {
      cwd: new URL(`../apps/${folder}/`, import.meta.url),
      shell: true,
      stdio: "inherit",
      // Source maps would double the size of the app.
      env: { ...process.env, T3CODE_WEB_SOURCEMAP: "false" },
    });
    child.on("error", reject);
    child.on("exit", (code) =>
      code === 0 ? resolve() : reject(new Error(`${folder} failed running ${task}.`)),
    );
  });

if (compact) {
  await run("server", "pack");
  await run("web", "build");
} else {
  await Promise.all([run("server", "pack"), run("web", "build")]);
}
if (checking) process.exit(0);
const client = new URL("../apps/server/dist/client/", import.meta.url);
await rm(client, { recursive: true, force: true });
await cp(new URL("../apps/web/dist/", import.meta.url), client, { recursive: true });

await import("./names.mjs");
console.log("Built. Restart the daemon to load it.");
