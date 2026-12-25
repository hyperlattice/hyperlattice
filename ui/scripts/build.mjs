// Builds the server and the interface side by side, then puts the interface where the server
// serves it from.
import { spawn } from "node:child_process";
import { cp, rm } from "node:fs/promises";

const run = (folder, command) =>
  new Promise((resolve, reject) => {
    const child = spawn(`pnpm exec vp ${command}`, {
      cwd: new URL(`../apps/${folder}/`, import.meta.url),
      shell: true,
      stdio: "inherit",
      // Source maps would double the size of the app.
      env: { ...process.env, T3CODE_WEB_SOURCEMAP: "false" },
    });
    child.on("error", reject);
    child.on("exit", (code) =>
      code === 0 ? resolve() : reject(new Error(`The ${folder} build failed.`)),
    );
  });

await Promise.all([run("server", "pack"), run("web", "build")]);
const client = new URL("../apps/server/dist/client/", import.meta.url);
await rm(client, { recursive: true, force: true });
await cp(new URL("../apps/web/dist/", import.meta.url), client, { recursive: true });

await import("./names.mjs");
console.log("Built. Restart the daemon to load it.");
