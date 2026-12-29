// Breaks each rule of check.mjs once. Run: node --test scripts/check.test.mjs
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, before, beforeEach, test } from "node:test";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL("..", import.meta.url));
const PROTOCOL = "crates/daemon/src/protocol.rs";
const LINKS = "ui/apps/web/src/hyperlattice/links.ts";
const FILES = [
  PROTOCOL,
  "crates/daemon/wire.json",
  "apps/desktop/src-tauri/src/main.rs",
  "ui/apps/server/package.json",
  LINKS,
  "ui/apps/web/src/hyperlattice/apps/apps.ts",
  "ui/apps/web/src/hyperlattice/talk/talks.ts",
];
const root = mkdtempSync(join(tmpdir(), "hl-check-"));
after(() => rmSync(root, { recursive: true, force: true }));

const git = (...args) => execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd: root, stdio: "ignore" });
const write = (path, text) => {
  mkdirSync(dirname(join(root, path)), { recursive: true });
  writeFileSync(join(root, path), text);
};
const edit = (path, from, to) => {
  const text = readFileSync(join(root, path), "utf8").replaceAll("\r\n", "\n");
  assert.ok(text.includes(from), `${path} no longer has: ${from}`);
  write(path, text.replace(from, () => to));
};
const check = (...args) => {
  const { stderr } = spawnSync(process.execPath, [join(here, "scripts/check.mjs"), ...args], {
    env: { ...process.env, CHECK_ROOT: root, CHECK_BASE: "base" },
    encoding: "utf8",
  });
  return stderr;
};

function restoreFiles() {
  rmSync(join(root, "ui"), { recursive: true, force: true });
  for (const file of FILES) {
    mkdirSync(dirname(join(root, file)), { recursive: true });
    cpSync(join(here, file), join(root, file));
  }
  write("AGENTS.md", "# Notes\n");
}

// Only the files under test vary. Reuse the same two immutable commits for every case.
before(() => {
  restoreFiles();
  git("init", "-q");
  git("add", "-A");
  git("commit", "-qm", "base");
  git("branch", "base");
  git("commit", "-qm", "work", "--allow-empty");
});
beforeEach(restoreFiles);

test("accepts the repository as it is", () => assert.equal(check(), ""));

test("rejects links back to upstream services, including downloads and sign-in prompts", () => {
  const links = ["https://app.t3.codes/", "//t3.tools/download", "Sign in to T3 Connect"];
  for (const [index, url] of links.entries()) {
    write(`ui/apps/web/src/hyperlattice/Help${index}.tsx`, `export const help = "${url}";`);
  }
  const problems = check();
  for (const index of links.keys()) assert.ok(problems.includes(`Help${index}.tsx: remove the upstream service`));
});

test("an old client must be able to call, or VERSION goes up", () => {
  edit(PROTOCOL, "    Unlink {\n        device: String,", "    Unlink {\n        device: String,\n        wipe: bool,");
  assert.match(check(), /raise VERSION above \d+:\n\s+Call::unlink\.wipe must be sent/);
  assert.match(check("--update"), /raise VERSION/, "an update must not hide it");
});

test("a field that old clients may leave out needs no new version", () => {
  edit(PROTOCOL, "    Unlink {\n        device: String,", "    Unlink {\n        device: String,\n        #[serde(default)]\n        wipe: bool,");
  assert.match(check(), /--update/);
  assert.equal(check("--update"), "");
});

test("a reply must keep what old clients read", () => {
  edit(PROTOCOL, "    /// Where its server answers on this machine.\n    pub origin: String,", "");
  assert.match(check(), /LinkedDevice\.origin is gone/);
  assert.match(check(), /links\.ts: `linkedDevice` reads "origin"/);
});

test("the interface reads every field of a reply", () => {
  edit(PROTOCOL, "    pub online: bool,\n    /// Where", "    pub online: bool,\n    pub nickname: Option<String>,\n    /// Where");
  assert.match(check(), /`linkedDevice` leaves out "nickname"/);
});

test("the interface only makes calls that exist and that the window passes on", () => {
  edit(LINKS, '{ method: "links" }', '{ method: "links" }\n  | { method: "poke" }\n  | { method: "settings" }');
  assert.match(check(), /"poke" is no call/);
  assert.match(check(), /main\.rs does not pass "settings" on/);
});

test("the interface sends what a call asks for, by its name", () => {
  edit(LINKS, 'method: "introduce"; params: { name: string }', 'method: "introduce"; params: { title: string }');
  assert.match(check(), /"introduce" has no "title"/);
  assert.match(check(), /"introduce" lacks "name"/);
});

test("new files stay out of the copied ones, unless a newer version brings them", () => {
  write("ui/apps/web/src/hyperlattice/Fine.tsx", "");
  assert.equal(check(), "");
  write("ui/apps/web/src/components/Ours.tsx", "");
  assert.match(check(), /components\/Ours\.tsx: new files go in/);
  edit("ui/apps/server/package.json", '"version": "', '"version": "9');
  assert.equal(check(), "");
});

test("the agents' notes stay short and point at files that exist", () => {
  write("AGENTS.md", `See \`docs/gone.md\`.${" more".repeat(600)}`);
  assert.match(check(), /bytes, over \d+/);
  assert.match(check(), /docs\/gone\.md does not exist/);
});
