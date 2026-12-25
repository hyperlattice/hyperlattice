// Fails when the built app still shows a name of T3 Code, or leads to a service of its makers.
import { readdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const LEFT =
  /(?<![\w$/@.-])(?:T3(?=['’ -]\p{L})(?![ -]Chat| (?:as|in|of|instanceof) )|T3CODE_\w+|t3code(?![\w$])|t3-code(?![\w$])|t3 (?!as |chat|connect)\p{L}+)|(?<![A-Za-z0-9$])t3_[a-z]\w+|[\w.]*t3\.codes[\w/.]*|(?<![\w.-])t3\.json|pingdotgg\/[\w-]+|apps\.apple\.com\/[^"'`\s]*t3-code[\w/-]*|com\.t3tools\.t3code|(?<![\w.-])t3\.tools(?![\w$])/gu;
const KEPT = new Set([
  // The list of models, and sound tools, that upstream offers to everyone as files.
  "pingdotgg/t3code",
  "pingdotgg/audio",
  // What the terminal's compiled part calls a function.
  "t3_write_pty",
  // In code for T3 Code's website, installer and updates, which this app has no way to reach.
  "app.t3.codes",
  "t3.codes/download",
  "t3.codes/install.ps1",
  "t3.codes/install.sh",
  "T3CODE_DESKTOP_UPDATE_REPOSITORY",
]);

const folder = fileURLToPath(new URL("../apps/server/dist/", import.meta.url));
const files = (await readdir(folder, { recursive: true })).filter((file) =>
  // The licenses name T3 Code, as they must.
  /(?<!licenses)\.(?:m?js|css|html|json|webmanifest)$/.test(file),
);
const found = new Map();
await Promise.all(
  files.map(async (file) => {
    const text = await readFile(join(folder, file), "utf8");
    for (const { 0: name, index } of text.matchAll(LEFT)) {
      const about = text.slice(Math.max(0, index - 40), index + 50).replaceAll("\n", " ");
      // `Origin.tsx` says what the app is based on, and `recentThreads.ts` names the other app.
      if (
        KEPT.has(name) ||
        /Based on T3 Code|built on the T3 Code|by T3 Tools, Inc|t3_code:\{name:/.test(about)
      )
        continue;
      found.set(`${name}\t${about}`, file);
    }
  }),
);
for (const [about, file] of found) console.error(`${file}\t${about}`);
if (found.size > 0) {
  throw new Error(
    `The app still has ${found.size} names of T3 Code. See apps/web/vite/rebrand.ts.`,
  );
}
