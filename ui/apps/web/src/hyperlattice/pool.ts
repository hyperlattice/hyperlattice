import {
  POOL_MAX_BYTES,
  POOL_MAX_FILES,
  PoolError,
  PoolMine,
  PoolOffer,
  PoolSkill,
  type EnvironmentId,
  type PoolAddInput,
  type PoolOfferInput,
  type PoolSkillSummary,
  type PoolTheme,
} from "@t3tools/contracts";
import { parseThemeFile } from "@t3tools/shared/themeFile";
import type { ThemeDefinition } from "@t3tools/shared/themePalettes";
import * as Schema from "effect/Schema";

import { poolRequest } from "./access";

async function read(id: EnvironmentId, path: string, body?: unknown, signal?: AbortSignal) {
  const response = await poolRequest(id, path, body, signal).catch(() => {
    throw new Error("Couldn’t reach this device. Check the link and try again.");
  });
  const contents: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    throw new Error(
      Schema.is(PoolError)(contents) ? contents.message : "The device refused this request.",
    );
  }
  return contents;
}

function checked<A>(schema: Schema.ConstraintDecoder<A>, value: unknown) {
  const data = Schema.decodeUnknownOption(schema)(value);
  if (data._tag === "None")
    throw new Error("This device returned an incompatible pool. Check its app version.");
  return data.value;
}

export const pool = {
  mine: async (id: EnvironmentId, signal: AbortSignal) =>
    checked(PoolMine, await read(id, "/mine", undefined, signal)),
  offered: async (id: EnvironmentId, signal: AbortSignal) =>
    checked(PoolOffer, await read(id, "", undefined, signal)),
  offer: (id: EnvironmentId, input: PoolOfferInput) => read(id, "/offer", input),
  add: (id: EnvironmentId, input: PoolAddInput) => read(id, "/add", input),
  skill: async (id: EnvironmentId, summary: PoolSkillSummary) => {
    const skill = checked(
      PoolSkill,
      await read(id, "/skill?name=" + encodeURIComponent(summary.name)),
    );
    if (skill.name !== summary.name || skill.digest !== summary.digest) {
      throw new Error("This skill has changed. Refresh the pool and review it again.");
    }
    return skill;
  },
};

export function colorsOnly(theme: ThemeDefinition): PoolTheme {
  const { id, label: name, appearance, colors, variants } = theme;
  return {
    id,
    name,
    file: { version: 1, id, name, appearance, colors, ...(variants ? { variants } : {}) },
  };
}

/** Validate colors and discard extra fields even if the sending device didn't. */
export function readColors(theme: PoolTheme): ThemeDefinition | null {
  try {
    const { id, label, appearance, colors, variants } = parseThemeFile(theme.file);
    if (theme.id !== id || theme.name !== label) return null;
    return { id, label, appearance, colors, ...(variants ? { variants } : {}) };
  } catch {
    return null;
  }
}

function texts(skill: PoolSkill | null) {
  const files = new Map<string, string>();
  if (!skill) return files;
  const decoder = new TextDecoder("utf-8", { fatal: true });
  let bytes = 0;
  for (const file of skill.files) {
    if (
      files.has(file.path) ||
      files.size >= POOL_MAX_FILES ||
      file.content.length > POOL_MAX_BYTES * 1.4
    ) {
      throw new Error("Invalid skill file list.");
    }
    const data = atob(file.content);
    bytes += data.length;
    if (bytes > POOL_MAX_BYTES) throw new Error("This skill is too large.");
    const buffer = new Uint8Array(data.length);
    for (let i = 0; i < data.length; i++) buffer[i] = data.charCodeAt(i);
    files.set(file.path, decoder.decode(buffer));
  }
  if (!files.has("SKILL.md")) throw new Error("This skill has no SKILL.md.");
  return files;
}

export function compareFiles(skill: PoolSkill, installed: PoolSkill | null) {
  const before = texts(installed);
  const after = texts(skill);
  const paths = new Set(["SKILL.md", ...after.keys(), ...before.keys()]);
  return [...paths].map((path) => ({
    path,
    before: before.get(path),
    after: after.get(path),
    change: !installed
      ? null
      : !after.has(path)
        ? "Removed"
        : !before.has(path)
          ? "Added"
          : before.get(path) === after.get(path)
            ? "Unchanged"
            : "Changed",
  }));
}
