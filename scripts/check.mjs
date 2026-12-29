// Rules about this repository that no compiler sees. Needs only Node and Git:
//   node scripts/check.mjs            checks them all
//   node scripts/check.mjs --update   accepts the daemon's messages as they are now
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = process.env.CHECK_ROOT ?? fileURLToPath(new URL("..", import.meta.url));
const read = (path) => readFileSync(join(root, path), "utf8").replaceAll("\r\n", "\n");
const git = (...args) =>
  execFileSync("git", args, { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] })
    .split("\n")
    .filter(Boolean);

const PROTOCOL = "crates/daemon/src/protocol.rs";
const DESKTOP = "apps/desktop/src-tauri/src/main.rs";
const OURS = "ui/apps/web/src/hyperlattice";
const WIRE = "crates/daemon/wire.json";

const snake = (name) => name.replace(/(?<!^)([A-Z])/g, "_$1").toLowerCase();

/** The text between the bracket at `from` and the one that closes it. */
function inside(text, from) {
  let depth = 0;
  for (let at = from; at < text.length; at++) {
    if ("{[(".includes(text[at])) depth++;
    else if ("}])".includes(text[at]) && --depth === 0) return text.slice(from + 1, at);
  }
  throw new Error(`Nothing closes: ${text.slice(from, from + 60)}`);
}

/** Splits at separators that are in no bracket. */
function split(text, separator) {
  const parts = [""];
  let depth = 0;
  for (const [at, char] of [...text].entries()) {
    if ("{[(<".includes(char)) depth++;
    else if ("}])".includes(char) || (char === ">" && !"=-".includes(text[at - 1]))) depth--;
    if (char === separator && depth === 0) parts.push("");
    else parts[parts.length - 1] += char;
  }
  return parts.map((part) => part.trim()).filter(Boolean);
}

/** `{ name: "Type" }`, with a `?` after the name of what may be left out. */
const fields = (body) =>
  Object.fromEntries(
    split(body, ",").map((field) => {
      const [, name, type] = /(?:pub )?(?:r#)?(\w+):\s*([^]+)$/.exec(field.replace(/#\[[^\]]*\]/g, ""));
      const optional = /#\[serde\([^\]]*\bdefault\b/.test(field) || type.startsWith("Option<");
      return [optional ? `${name}?` : name, type.replace(/\s+/g, "")];
    }),
  );

function readProtocol(text) {
  const code = text.replace(/\/\/.*$/gm, "");
  const version = Number(/const VERSION: u32 = (\d+)/.exec(code)[1]);
  const types = {};
  for (const found of code.matchAll(/pub (struct|enum) (\w+) (?=\{)/g)) {
    const body = inside(code, found.index + found[0].length);
    types[found[2]] =
      found[1] === "struct"
        ? { fields: fields(body) }
        : {
            variants: Object.fromEntries(
              split(body, ",").map((variant) => {
                const bare = variant.replace(/^(?:#\[[^\]]*\]\s*)+/, "");
                const [name] = /^\w+/.exec(bare);
                const rest = bare.slice(name.length).trim();
                if (rest.startsWith("{")) return [snake(name), fields(inside(rest, 0))];
                return [snake(name), rest.startsWith("(") ? inside(rest, 0).trim() : null];
              }),
            ),
          };
  }
  return { version, types };
}

/** The types that a client sends. For these, a new field that must be there shuts old clients out. */
function sent(types) {
  const seen = new Set();
  const visit = (name) => {
    if (seen.has(name) || !types[name]) return;
    seen.add(name);
    for (const word of JSON.stringify(types[name]).match(/\w+/g)) visit(word);
  };
  visit("Request");
  return seen;
}

/** What a client from before the change could no longer read or send. */
function breaks(before, now) {
  const found = [];
  const requests = sent(now);
  const compare = (where, old, next, request) => {
    if (old === null || next === null || typeof old === "string" || typeof next === "string") {
      if (JSON.stringify(old) !== JSON.stringify(next)) found.push(`${where} changed`);
      return;
    }
    const plain = (all) => new Map(Object.entries(all).map(([k, type]) => [k.replace("?", ""), { type, optional: k.endsWith("?") }]));
    const [was, is] = [plain(old), plain(next)];
    for (const [name, { type }] of was) {
      if (!is.has(name)) found.push(`${where}.${name} is gone`);
      else if (is.get(name).type !== type) found.push(`${where}.${name} was ${type}`);
    }
    for (const [name, { optional }] of is) {
      if (request && !optional && !(was.has(name) && !was.get(name).optional)) {
        found.push(`${where}.${name} must be sent; #[serde(default)] would let old clients leave it out`);
      }
    }
  };
  for (const [name, old] of Object.entries(before)) {
    const next = now[name];
    if (!next) found.push(`${name} is gone`);
    else if (old.fields && next.fields) compare(name, old.fields, next.fields, requests.has(name));
    else if (old.variants && next.variants) {
      for (const [variant, was] of Object.entries(old.variants)) {
        if (variant in next.variants) compare(`${name}::${variant}`, was, next.variants[variant], requests.has(name));
        else found.push(`${name}::${variant} is gone`);
      }
      // A client chooses what it calls, but not what it is told.
      if (!["Call", "AgentCall"].includes(name)) {
        for (const variant of Object.keys(next.variants)) {
          if (!(variant in old.variants)) found.push(`${name}::${variant} is new, and an old client can't read it`);
        }
      }
    } else found.push(`${name} changed`);
  }
  return found;
}

function checkVersion(protocol) {
  if (process.argv.includes("--update")) {
    const before = existsSync(join(root, WIRE)) ? JSON.parse(read(WIRE)) : null;
    const broken = before?.version === protocol.version ? breaks(before.types, protocol.types) : [];
    if (broken.length === 0) writeFileSync(join(root, WIRE), `${JSON.stringify(protocol, null, 1)}\n`);
  }
  const accepted = JSON.parse(read(WIRE));
  if (JSON.stringify(accepted) === JSON.stringify(protocol)) return [];
  const broken = accepted.version === protocol.version ? breaks(accepted.types, protocol.types) : [];
  return broken.length > 0
    ? [`${PROTOCOL}: an older client can't use these messages, so raise VERSION above ${protocol.version}:\n    ${broken.join("\n    ")}`]
    : [`${PROTOCOL}: the messages changed. Run: node scripts/check.mjs --update`];
}

/** The replies that the interface reads, by the constant that reads them. */
const MIRRORS = {
  "links.ts": { person: "Person", share: "Share", linkedDevice: "LinkedDevice", invite: "DeviceInvite", links: "Links", offer: "Offer" },
  "apps/apps.ts": { app: "App", apps: "Apps" },
  "talk/talks.ts": { message: "TalkMessage", summary: "TalkSummary", talks: "Talks", talk: "Talk" },
};

function checkMirror({ types }) {
  const problems = [];
  const calls = types.Call.variants;
  const desktop = read(DESKTOP);
  const start = desktop.search(/fn links\(/);
  const passed = new Set(
    [...inside(desktop, desktop.indexOf("{", start)).matchAll(/Call::(\w+)/g)].map(([, name]) => snake(name)),
  );
  const names = (all) => Object.keys(all ?? {}).map((name) => name.replace("?", ""));
  for (const file of readdirSync(join(root, OURS), { recursive: true }).map((name) => name.replaceAll("\\", "/"))) {
    if (!/\.tsx?$/.test(file) || file.includes(".test.")) continue;
    const code = read(`${OURS}/${file}`).replace(/\/\*[^]*?\*\/|\/\/ .*$/gm, "");
    const say = (text) => problems.push(`${OURS}/${file}: ${text}`);
    if (/(?:https?:)?\/\/(?:[\w-]+\.)*t3\.(?:codes|tools)\b|com\.t3tools\.t3code\b|apps\.apple\.com\/[^"'\s]*t3-code|\bT3 Connect\b/i.test(code)) {
      say("remove the upstream service link or sign-in prompt");
    }
    const declared = /^type Call =([^]*?);\n\n/m.exec(code)?.[1] ?? "";
    for (const [, method, params] of declared.matchAll(/method: "(\w+)"(?:;\s*params: \{([^]*?)\};?\s*\})?/g)) {
      if (!(method in calls)) {
        say(`"${method}" is no call in ${PROTOCOL}`);
        continue;
      }
      if (!passed.has(method)) say(`${DESKTOP} does not pass "${method}" on; add it to \`links\``);
      const given = split(params ?? "", ";").map((param) => /^\w+/.exec(param)[0]);
      const known = calls[method] && typeof calls[method] === "object" ? calls[method] : {};
      for (const name of given) if (!names(known).includes(name)) say(`"${method}" has no "${name}" in ${PROTOCOL}`);
      for (const name of Object.keys(known)) {
        if (!name.endsWith("?") && !given.includes(name)) say(`"${method}" lacks "${name}", which ${PROTOCOL} asks for`);
      }
    }
    for (const [name, type] of Object.entries(MIRRORS[file] ?? {})) {
      const at = code.search(new RegExp(`^const ${name} = v\\.object\\(`, "m"));
      if (at < 0) {
        say(`\`${name}\` no longer reads ${type}; change MIRRORS in scripts/check.mjs`);
        continue;
      }
      const here = split(inside(code, code.indexOf("{", at)), ",").map((field) => /^\w+/.exec(field)[0]);
      const there = names(types[type]?.fields);
      for (const field of here) if (!there.includes(field)) say(`\`${name}\` reads "${field}", which ${type} in ${PROTOCOL} lacks`);
      for (const field of there) if (!here.includes(field)) say(`\`${name}\` leaves out "${field}" of ${type} in ${PROTOCOL}`);
    }
  }
  return problems;
}

/** Files of ours among copied ones make a newer T3 Code hard to merge. */
function checkPlace() {
  let base = git("merge-base", "HEAD", process.env.CHECK_BASE ?? "origin/main")[0];
  if (base === git("rev-parse", "HEAD")[0]) base = git("rev-parse", "HEAD~1")[0];
  const upstream = "ui/apps/server/package.json";
  const version = (text) => JSON.parse(text).version;
  // The files of a newer T3 Code come with its version.
  if (version(git("show", `${base}:${upstream}`).join("\n")) !== version(read(upstream))) return [];
  const added = [
    ...git("diff", "--name-only", "--no-renames", "--diff-filter=A", base, "--", "ui"),
    ...git("ls-files", "--others", "--exclude-standard", "--", "ui"),
  ];
  return added
    .filter((file) => /^ui\/(?:apps\/\w+|packages\/[\w-]+)\/src\//.test(file))
    // The router only finds pages in this folder.
    .filter((file) => !file.includes("/src/hyperlattice/") && !file.startsWith("ui/apps/web/src/routes/"))
    .map((file) => `${file}: new files go in ui/apps/web/src/hyperlattice or ui/apps/server/src/hyperlattice`);
}

/** Agents read this before every task. A rule that a check can hold belongs in the check. */
const LIMIT = 1000;
function checkNotes() {
  const problems = [];
  const size = Buffer.byteLength(read("AGENTS.md"));
  if (size > LIMIT) problems.push(`AGENTS.md: ${size} bytes, over ${LIMIT}. Turn a rule into a check, such as one in scripts/check.mjs`);
  for (const file of ["AGENTS.md", ...git("ls-files", "README.md", "docs/*.md", "benchmarks/*.md")]) {
    if (!existsSync(join(root, file))) continue;
    const text = read(file);
    const paths = [
      ...[...text.matchAll(/\]\((?!\w+:|#)([^)#\s]+)/g)].map(([, path]) => join(dirname(file), path)),
      ...[...text.matchAll(/`((?:apps|crates|docs|scripts|ui)\/[\w./-]+)`/g)].map(([, path]) => path),
    ];
    for (const path of paths) {
      if (!existsSync(join(root, path)) && !path.includes("/dist")) problems.push(`${file}: ${path} does not exist`);
    }
  }
  return problems;
}

const protocol = readProtocol(read(PROTOCOL));
const problems = [...checkVersion(protocol), ...checkMirror(protocol), ...checkPlace(), ...checkNotes()];
for (const problem of problems) console.error(problem);
if (problems.length > 0) process.exit(1);
