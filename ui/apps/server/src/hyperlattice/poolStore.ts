/** One manifest for both published versions and the provenance of local copies. */
import { randomUUID } from "node:crypto";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import {
  type PoolAddInput,
  PoolDigest,
  type PoolMine,
  PoolName,
  type PoolOffer,
  PoolOfferInput,
  type PoolTheme,
} from "@t3tools/contracts";
import { parseThemeFile } from "@t3tools/shared/themeFile";
import * as Schema from "effect/Schema";

import { catalog, inspectFiles, PoolFailure, readSkill, statIfPresent } from "./poolFiles.ts";

const Manifest = Schema.Struct({
  ...PoolOfferInput.fields,
  installed: Schema.Array(
    Schema.Struct({ name: PoolName, from: Schema.String, digest: PoolDigest }),
  ),
});
type Manifest = typeof Manifest.Type;
const parse = Schema.decodeUnknownSync(Schema.fromJsonString(Manifest));
const CHANGED = "The skill changed. Refresh the pool and review it again.";
const UNAVAILABLE = "This skill is not shared.";
const DUPLICATE =
  "A skill with this name already exists. Only unmodified pool copies can be updated.";

function colorsOnly(theme: PoolTheme): PoolTheme {
  try {
    const { id, label: name, appearance, colors, variants } = parseThemeFile(theme.file);
    if (theme.id === id && name === theme.name) {
      return {
        id,
        name,
        file: { version: 1, id, name, appearance, colors, ...(variants ? { variants } : {}) },
      };
    }
  } catch {
    // Never echo untrusted color values or parser details to the client.
  }
  throw new PoolFailure("This theme is invalid.");
}

// Bound open handles and peak memory even with hundreds of multi-file skills.
async function scan<T, R>(items: readonly T[], read: (item: T) => Promise<R>): Promise<R[]> {
  const results = new Array<R>(items.length);
  let next = 0;
  async function worker() {
    while (next < items.length) {
      const index = next++;
      results[index] = await read(items[index]!);
    }
  }
  await Promise.all(Array.from({ length: Math.min(4, items.length) }, worker));
  return results;
}

export function makePool(home: string, baseDir: string) {
  const manifest = path.join(baseDir, "pool.json");

  async function load(): Promise<Manifest> {
    const stat = await statIfPresent(manifest);
    if (!stat) return { skills: [], themes: [], installed: [] };
    if (!stat.isFile() || stat.nlink !== 1) throw new PoolFailure("Cannot read the pool.", 500);
    const state = parse(await fs.readFile(manifest, "utf8"));
    return { ...state, themes: state.themes.map(colorsOnly) };
  }

  async function save(next: Manifest) {
    const temp = manifest + "." + randomUUID();
    await fs.writeFile(temp, JSON.stringify(next), { flag: "wx", mode: 0o600 });
    try {
      await fs.rename(temp, manifest);
    } finally {
      await fs.rm(temp, { force: true }).catch(() => {});
    }
  }

  async function mine(): Promise<PoolMine> {
    const [{ candidates }, state] = await Promise.all([catalog(home), load()]);
    const installed = new Map(state.installed.map((entry) => [entry.name, entry]));
    const pins = new Map(state.skills.map((entry) => [entry.name, entry.digest]));
    const skills = await scan([...candidates.values()], async ({ name, folder, problem }) => {
      try {
        if (problem) throw new PoolFailure(problem);
        const { summary } = await readSkill(name, folder);
        const copy = installed.get(name);
        return {
          ...summary,
          offered: pins.get(name) === summary.digest,
          added: copy ? { from: copy.from, digest: copy.digest } : null,
          problem: null,
        };
      } catch (error) {
        return {
          name,
          description: "",
          files: 0,
          bytes: 0,
          digest: PoolDigest.make("0".repeat(64)),
          offered: false,
          added: null,
          problem: error instanceof PoolFailure ? error.message : "Cannot read this skill.",
        };
      }
    });
    return { skills: skills.sort((a, b) => a.name.localeCompare(b.name)), themes: state.themes };
  }

  async function offered(): Promise<PoolOffer> {
    const state = await load();
    if (state.skills.length === 0) return { skills: [], themes: state.themes };
    const { candidates } = await catalog(home);
    const summaries = await scan(state.skills, async ({ name, digest }) => {
      const entry = candidates.get(name.toLowerCase());
      if (entry?.name !== name || entry.problem) return null;
      const result = await readSkill(name, entry.folder).catch(() => null);
      return result?.summary.digest === digest ? result.summary : null;
    });
    return { skills: summaries.filter((summary) => summary !== null), themes: state.themes };
  }

  async function skill(name: PoolName, owner: boolean) {
    const pin = (await load()).skills.find((entry) => entry.name === name);
    if (!owner && !pin) throw new PoolFailure(UNAVAILABLE, 404);
    const { candidates } = await catalog(home);
    const entry = candidates.get(name.toLowerCase());
    if (entry?.name === name && !entry.problem) {
      const result = await readSkill(name, entry.folder).catch(() => null);
      if (result && (owner || pin?.digest === result.skill.digest)) return result.skill;
    }
    throw new PoolFailure(UNAVAILABLE, 404);
  }

  async function offer(input: PoolOfferInput) {
    const state = await load();
    const themes = input.themes.map(colorsOnly);
    const { skills } = input;
    if (
      new Set(skills.map((skill) => skill.name)).size !== skills.length ||
      new Set(themes.map((theme) => theme.id)).size !== themes.length
    ) {
      throw new PoolFailure("Duplicate skills or themes.");
    }
    // Removing all offers should work even when the skills directory has become inaccessible.
    if (skills.length) {
      const { candidates } = await catalog(home);
      for (const { name, digest } of skills) {
        const entry = candidates.get(name.toLowerCase());
        if (
          entry?.name !== name ||
          entry.problem ||
          (await readSkill(name, entry.folder)).summary.digest !== digest
        ) {
          throw new PoolFailure(CHANGED, 409);
        }
      }
    }
    await save({ ...state, skills, themes });
    return {};
  }

  async function add(input: PoolAddInput) {
    const { name, digest } = input.skill;
    const { skill } = inspectFiles(name, input.skill.files);
    if (skill.digest !== digest) throw new PoolFailure(CHANGED, 409);
    const state = await load();
    const { candidates, destination } = await catalog(home);
    const folder = path.join(destination, name);
    const entry = candidates.get(name.toLowerCase());
    const previous = state.installed.find((copy) => copy.name === name);
    if (input.replaces === null) {
      if (entry || (await statIfPresent(folder))) throw new PoolFailure(DUPLICATE, 409);
    } else if (
      entry?.folder !== folder ||
      entry.problem ||
      previous?.digest !== input.replaces ||
      (await readSkill(name, folder)).skill.digest !== input.replaces
    ) {
      throw new PoolFailure(DUPLICATE, 409);
    }

    // Stage outside the skill search path. A failed swap or manifest write restores the old tree.
    await fs.mkdir(destination, { recursive: true, mode: 0o700 });
    if (path.relative(destination, await fs.realpath(destination)))
      throw new PoolFailure(DUPLICATE, 409);
    const temp = await fs.mkdtemp(path.join(path.dirname(destination), ".pool-"));
    const staged = path.join(temp, "next");
    const backup = path.join(temp, "previous");
    let backedUp = false;
    let swapped = false;
    try {
      for (const file of skill.files) {
        const target = path.join(staged, file.path);
        await fs.mkdir(path.dirname(target), { recursive: true, mode: 0o700 });
        await fs.writeFile(target, file.content, { encoding: "base64", mode: 0o600, flag: "wx" });
      }
      if (input.replaces !== null) {
        await fs.rename(folder, backup);
        backedUp = true;
        if ((await readSkill(name, backup)).skill.digest !== input.replaces) {
          throw new PoolFailure(CHANGED, 409);
        }
      }
      if (await statIfPresent(folder)) throw new PoolFailure(DUPLICATE, 409);
      await fs.rename(staged, folder);
      swapped = true;
      await save({
        ...state,
        skills: state.skills.filter((pin) => pin.name !== name),
        installed: [
          ...state.installed.filter((copy) => copy.name !== name),
          { name, digest, from: input.from },
        ],
      });
      backedUp = false;
      return {};
    } catch (error) {
      if (swapped) await fs.rename(folder, staged);
      if (backedUp) {
        await fs.rename(backup, folder);
        backedUp = false;
      }
      throw error;
    } finally {
      // Never delete the backup if a concurrent filesystem change prevented rollback.
      if (!backedUp) await fs.rm(temp, { recursive: true, force: true }).catch(() => {});
    }
  }

  return { mine, offered, skill, offer, add };
}
