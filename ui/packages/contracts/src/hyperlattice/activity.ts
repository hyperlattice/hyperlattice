/**
 * What the agents of linked people are doing in repositories you also have. The app reads it from
 * the devices that share a project with you, and tells your own server, whose agents can ask for it.
 */
import * as Schema from "effect/Schema";

import { NonNegativeInt } from "../baseSchemas.ts";

export const ACTIVITY_PATH = "/api/hyperlattice/activity";
export const ACTIVITY_MAX_THREADS = 40;
export const ACTIVITY_MAX_FILES = 40;
/** The app repeats its report this often, so that the server can tell it is still there. */
export const ACTIVITY_REPEAT_MS = 60_000;
/** How long finished work stays interesting to others. */
export const ACTIVITY_DONE_MS = 2 * 60 * 60_000;

/** The longest texts. All but `file` and `repository` are what someone else wrote or chose. */
export const ACTIVITY_LENGTH = {
  repository: 300,
  person: 80,
  device: 80,
  title: 120,
  agent: 60,
  model: 80,
  branch: 200,
  file: 300,
} as const;

const line = (field: keyof typeof ACTIVITY_LENGTH) =>
  Schema.String.check(Schema.isMaxLength(ACTIVITY_LENGTH[field]));

/** `waiting` for its person. `done` ended within `ACTIVITY_DONE_MS`. */
export const ActivityState = Schema.Literals(["working", "waiting", "done"]);
export type ActivityState = typeof ActivityState.Type;

export const ActivityThread = Schema.Struct({
  /** `repositoryGroupingKeyOf` its project's repository. */
  repository: line("repository"),
  person: line("person"),
  device: line("device"),
  title: line("title"),
  agent: line("agent"),
  model: line("model"),
  state: ActivityState,
  branch: Schema.NullOr(line("branch")),
  /** From the repository's root, newest first. `null` when they could not be read. */
  files: Schema.NullOr(Schema.Array(line("file")).check(Schema.isMaxLength(ACTIVITY_MAX_FILES))),
  /** Changed files that `files` leaves out. */
  moreFiles: NonNegativeInt,
  /** Milliseconds since 1970, by the clock of the device it is on. */
  updatedAt: Schema.Finite,
});
export type ActivityThread = typeof ActivityThread.Type;

/** `POST /`, for the owner: replaces everything that was reported before. */
export const ActivityReport = Schema.Struct({
  threads: Schema.Array(ActivityThread).check(Schema.isMaxLength(ACTIVITY_MAX_THREADS)),
});
export type ActivityReport = typeof ActivityReport.Type;

/** One line without control, direction or invisible characters, cut to what the report allows. */
export function activityLine(text: string, field: keyof typeof ACTIVITY_LENGTH) {
  const plain = text
    .replace(/[\p{Cc}\p{Zl}\p{Zp}]+/gu, " ")
    .replace(/[\p{Cf}\p{Cs}]+/gu, "")
    .trim();
  const max = ACTIVITY_LENGTH[field];
  if (plain.length <= max) return plain;
  // Not in the middle of a character that takes two units.
  return plain.slice(0, max - 1).replace(/[\uD800-\uDBFF]$/, "") + "…";
}

const fileKey = (path: string) =>
  path
    .replaceAll("\\", "/")
    .replace(/^(?:\.\/)+/, "")
    .replace(/\/+$/, "")
    .toLowerCase();

/** Whether `file` is `path` or inside it. Windows and macOS ignore case, so this does too. */
export function isUnder(file: string, path: string) {
  const at = fileKey(path);
  const key = fileKey(file);
  return at === "" || at === "." || key === at || key.startsWith(at + "/");
}

/** Match several threads against one snapshot of local changes. */
export function filesInCommonWith(yours: ReadonlyArray<string>) {
  if (yours.length === 0) return () => [];
  const known = new Set(yours.map(fileKey));
  return (theirs: ReadonlyArray<string>) => theirs.filter((file) => known.has(fileKey(file)));
}

export function sameFiles(theirs: ReadonlyArray<string>, yours: ReadonlyArray<string>) {
  return filesInCommonWith(yours)(theirs);
}
