/**
 * Only the skill's directory entry may be an alias to a personal collection. Within the
 * directory, every file must be safe to copy verbatim and inspect before installing it.
 */
import { isUtf8 } from "node:buffer";
import { createHash } from "node:crypto";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import {
  POOL_MAX_BYTES,
  POOL_MAX_FILES,
  PoolDigest,
  type PoolFile,
  PoolName,
  type PoolSkill,
  type PoolSkillSummary,
} from "@t3tools/contracts";
import * as Schema from "effect/Schema";

export class PoolFailure extends Error {
  readonly status: number;

  constructor(message: string, status = 400) {
    super(message);
    this.status = status;
  }
}

const MAX_ENTRIES = POOL_MAX_FILES * 2;
const TOO_LARGE = "Skills are limited to 200 files, 400 total entries and 2 MiB.";
const LINK = "Links and special files inside skills cannot be shared.";
const INVALID_PATH = "Hidden, private or non-portable filenames cannot be shared.";
const PRIVATE =
  /^(?:credentials?|secrets?|auth|id_(?:rsa|dsa|ed25519|ecdsa)|netrc|kubeconfig|service[-_]account)(?:[.-]|$)|\.(?:pem|key|p12|pfx|jks|keystore|env|kdbx)$/i;
const DEVICE = /^(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])(?:\.|$)/i;
const TOKENS = [
  /-----BEGIN [A-Z ]*PRIVATE KEY-----/,
  /\b(?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16}\b/,
  /\b(?:gh[pousr]_|github_pat_|gl[a-z]{2,5}-|sk-|npm_|whsec_|AIza|ya29\.|GOCSPX-|tskey-)[0-9A-Za-z_+./=-]{16,}/,
  /\b(?:xox[a-z]-|xapp-|[sr]k_(?:live|test)_|https:\/\/hooks\.slack\.com\/)[\w/-]{10,}/,
  /\beyJ[\w-]{10,}\.eyJ[\w-]{10,}\.[\w-]*/,
  /(?:passw(?:or)?d|passphrase|pwd|secret|token|credential|(?:api|access|private|encryption|signing)[_-]?key)["']?\s*[:=]\s*["']?[\w.+/=-]{8,}/i,
  /\b(?:bearer|basic)\s+[\w.+/=-]{12,}|:\/\/[^\s/:@]+:[^\s/@]+@/i,
];

function safePart(part: string) {
  if (
    !/^[\p{L}\p{N}_@+-][\p{L}\p{N}\p{M}_.@+ ()-]*$/u.test(part) ||
    /[. ]$/.test(part) ||
    PRIVATE.test(part) ||
    DEVICE.test(part)
  ) {
    throw new PoolFailure(INVALID_PATH);
  }
}

function safeFilePath(file: string) {
  const parts = file.split("/");
  if (file.length > 240 || parts.length > 20) throw new PoolFailure(INVALID_PATH);
  for (const part of parts) safePart(part);
}

export function inspectFiles(name: PoolName, files: readonly PoolFile[]) {
  safePart(name);
  if (files.length > POOL_MAX_FILES) throw new PoolFailure(TOO_LARGE);
  const seen = new Map<string, string>();
  let bytes = 0;
  let description: string | undefined;
  const sorted = files
    .map(({ path, content }) => ({ path, content }))
    .sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));

  for (const file of sorted) {
    safeFilePath(file.path);
    // Reject case and Unicode aliases, including two spellings of a parent directory.
    let prefix = "";
    for (const part of file.path.split("/")) {
      prefix = prefix ? prefix + "/" + part : part;
      const key = prefix.normalize("NFC").toLowerCase();
      const entry = prefix === file.path ? prefix : prefix + "/";
      if (seen.has(key) && (seen.get(key) !== entry || entry === prefix)) {
        throw new PoolFailure("Conflicting names in this skill.");
      }
      seen.set(key, entry);
      if (seen.size > MAX_ENTRIES) throw new PoolFailure(TOO_LARGE);
    }
    const buffer = Buffer.from(file.content, "base64");
    bytes += buffer.length;
    if (bytes > POOL_MAX_BYTES) throw new PoolFailure(TOO_LARGE);
    if (buffer.toString("base64") !== file.content || !isUtf8(buffer) || buffer.includes(0)) {
      throw new PoolFailure("Only UTF-8 text files can be reviewed and shared.");
    }
    const text = buffer.toString("utf8");
    if (TOKENS.some((token) => token.test(text) || token.test(file.path))) {
      throw new PoolFailure("This skill appears to contain a credential.");
    }
    if (file.path === "SKILL.md" && text.trim()) {
      description = /^description:[ \t]*(.+)$/im.exec(text)?.[1]?.trim().slice(0, 300) ?? "";
    }
  }
  if (description === undefined) throw new PoolFailure("A skill needs a nonempty SKILL.md.");
  const digest = PoolDigest.make(createHash("sha256").update(JSON.stringify(sorted)).digest("hex"));
  const skill: PoolSkill = { name, files: sorted, digest };
  const summary: PoolSkillSummary = { name, digest, description, files: files.length, bytes };
  return { skill, summary };
}

export async function statIfPresent(file: string) {
  return fs.lstat(file).catch((error: NodeJS.ErrnoException) => {
    if (error.code === "ENOENT") return undefined;
    throw error;
  });
}

export async function readSkill(name: PoolName, folder: string) {
  const files: PoolFile[] = [];
  let bytes = 0;
  let entries = 0;

  async function visit(dir: string, prefix: string): Promise<void> {
    if (!(await fs.lstat(dir)).isDirectory() || path.relative(dir, await fs.realpath(dir))) {
      throw new PoolFailure(LINK);
    }
    for await (const entry of await fs.opendir(dir)) {
      if (++entries > MAX_ENTRIES) throw new PoolFailure(TOO_LARGE);
      const relative = prefix + entry.name;
      safeFilePath(relative);
      const file = path.join(dir, entry.name);
      const stat = await fs.lstat(file);
      if (stat.isDirectory()) {
        await visit(file, relative + "/");
        continue;
      }
      if (!stat.isFile() || stat.nlink !== 1) throw new PoolFailure(LINK);
      bytes += stat.size;
      if (bytes > POOL_MAX_BYTES || files.length >= POOL_MAX_FILES)
        throw new PoolFailure(TOO_LARGE);
      const handle = await fs.open(file, fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW ?? 0));
      try {
        const opened = await handle.stat();
        if (opened.dev !== stat.dev || opened.ino !== stat.ino || opened.nlink !== 1) {
          throw new PoolFailure(LINK);
        }
        const data = Buffer.alloc(stat.size + 1);
        if ((await handle.read(data)).bytesRead !== stat.size) {
          throw new PoolFailure("The skill changed. Review it again.", 409);
        }
        files.push({ path: relative, content: data.subarray(0, stat.size).toString("base64") });
      } finally {
        await handle.close();
      }
    }
  }
  await visit(folder, "");
  return inspectFiles(name, files);
}

export type LocalSkill = { name: PoolName; folder: string; problem?: string };
const validName = Schema.is(PoolName);

/** The personal agents and Claude roots commonly point at the same ~/skills directory. */
export async function catalog(home: string) {
  const candidates = new Map<string, LocalSkill>();
  const roots = new Set<string>();
  let destination = path.join(home, ".agents", "skills");

  for (const agent of [".agents", ".codex", ".claude"]) {
    const base = path.join(home, agent);
    const root = path.join(base, "skills");
    const parent = await statIfPresent(base);
    if (!parent) continue;
    if (!parent.isDirectory()) throw new PoolFailure("A skill root has an unsafe parent.");
    const stat = await statIfPresent(root);
    if (!stat) continue;
    const real = await fs.realpath(root);
    if (path.relative(root, real) && path.relative(path.join(home, "skills"), real)) {
      throw new PoolFailure("A skill root links to an unexpected destination.");
    }
    if (agent === ".agents") destination = real;
    if (roots.has(real)) continue;
    roots.add(real);
    for (const entry of await fs.readdir(real, { withFileTypes: true })) {
      if (!validName(entry.name) || !(entry.isDirectory() || entry.isSymbolicLink())) continue;
      const name = entry.name;
      const key = name.toLowerCase();
      let folder = path.join(real, name);
      let problem: string | undefined;
      if (entry.isSymbolicLink()) {
        const target = await fs.realpath(folder).catch(() => "");
        const collection =
          target && path.relative(home, path.dirname(target)).split(path.sep).join("/");
        // Personal skills are sometimes junctions to a checked-out skills collection.
        if (
          !/^(?:[\w-]+-)?skills(?:\/global)?$/.test(collection) ||
          path.basename(target) !== name
        ) {
          problem = LINK;
        } else {
          folder = target;
        }
      }
      if (!problem && !(await statIfPresent(path.join(folder, "SKILL.md")))) continue;
      const other = candidates.get(key);
      if (other && other.folder !== folder) problem = "More than one personal skill has this name.";
      candidates.set(key, { name, folder, ...(problem ? { problem } : {}) });
    }
  }
  return { candidates, destination };
}
