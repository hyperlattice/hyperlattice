/** The daemon's wire format. Mirrors `hl_core::observe` and `hl_daemon::protocol`. */
import * as v from "valibot";

const MachineId = v.pipe(v.string(), v.brand("MachineId"));
const ThreadId = v.pipe(v.string(), v.brand("ThreadId"));
const WorktreeId = v.pipe(v.string(), v.brand("WorktreeId"));
export type MachineId = v.InferOutput<typeof MachineId>;
export type ThreadId = v.InferOutput<typeof ThreadId>;
export type WorktreeId = v.InferOutput<typeof WorktreeId>;

const Tool = v.picklist(["t3_code", "claude_code", "codex", "cursor", "devin"]);
export type Tool = v.InferOutput<typeof Tool>;

export const Thread = v.object({
  id: ThreadId,
  machine: MachineId,
  tool: Tool,
  title: v.string(),
  state: v.picklist(["working", "blocked", "idle"]),
  /** `null` on another person's machine. */
  cwd: v.nullable(v.string()),
  worktrees: v.array(WorktreeId),
  updated_at: v.string(),
});
export type Thread = v.InferOutput<typeof Thread>;

export const Worktree = v.object({
  id: WorktreeId,
  machine: MachineId,
  repo: v.object({ name: v.string() }),
  path: v.nullable(v.string()),
  branch: v.nullable(v.string()),
});
export type Worktree = v.InferOutput<typeof Worktree>;

const Author = v.variant("kind", [
  v.object({
    kind: v.literal("thread"),
    thread: ThreadId,
    certainty: v.picklist(["likely", "certain"]),
  }),
  v.object({ kind: v.literal("unknown") }),
]);
export type Author = v.InferOutput<typeof Author>;

const Hunk = v.object({
  old_start: v.number(),
  old_lines: v.number(),
  new_start: v.number(),
  new_lines: v.number(),
  lines: v.array(v.string()),
});
export type Hunk = v.InferOutput<typeof Hunk>;

const Body = v.union([
  v.object({ hunks: v.array(Hunk) }),
  v.object({ opaque: v.picklist(["binary", "too_large"]) }),
]);
export type Body = v.InferOutput<typeof Body>;

const ChangeKind = v.picklist(["added", "modified", "deleted"]);
export type ChangeKind = v.InferOutput<typeof ChangeKind>;

const stamp = { seq: v.number(), at: v.string() };

export const ChangeEvent = v.object({
  ...stamp,
  type: v.literal("change"),
  worktree: WorktreeId,
  path: v.string(),
  kind: ChangeKind,
  body: Body,
  author: Author,
});
export type ChangeEvent = v.InferOutput<typeof ChangeEvent>;

const Event = v.variant("type", [
  ChangeEvent,
  v.object({ ...stamp, type: v.literal("thread"), ...Thread.entries }),
  v.object({ ...stamp, type: v.literal("worktree"), ...Worktree.entries }),
  v.object({
    ...stamp,
    type: v.literal("attribution"),
    change: v.number(),
    author: Author,
  }),
  v.object({ ...stamp, type: v.literal("loop"), op: v.unknown() }),
]);
export type Event = v.InferOutput<typeof Event>;

const Cursor = v.object({ log: v.string(), seq: v.number() });
export type Cursor = v.InferOutput<typeof Cursor>;

export const Message = v.union([
  v.object({ reply: v.object({ id: v.number(), result: v.unknown() }) }),
  v.object({ error: v.object({ id: v.number(), message: v.string() }) }),
  v.object({ event: Event }),
  v.object({ reset: Cursor }),
]);

export const Status = v.object({
  machine: v.object({ name: v.string() }),
  version: v.string(),
  paused: v.boolean(),
  built_in_deny: v.array(v.string()),
});
export type Status = v.InferOutput<typeof Status>;

export const Subscribed = v.object({ cursor: Cursor, reset: v.boolean() });

export const FileDiff = v.object({
  path: v.string(),
  kind: ChangeKind,
  body: Body,
  authors: v.array(Author),
});
export type FileDiff = v.InferOutput<typeof FileDiff>;

export const Diff = v.object({ files: v.array(FileDiff) });

export const Revision = v.object({
  before: v.nullable(v.string()),
  after: v.nullable(v.string()),
  authors: v.array(Author),
  lines: v.array(v.nullable(v.number())),
});
export type Revision = v.InferOutput<typeof Revision>;

const Sharing = v.picklist(["off", "loop", "org"]);
export type Sharing = v.InferOutput<typeof Sharing>;

/** Loose, so that settings this app does not show survive being saved. */
export const Settings = v.looseObject({
  machine_name: v.nullable(v.string()),
  paused: v.boolean(),
  deny: v.array(v.string()),
  sharing: v.record(v.string(), Sharing),
  environments: v.record(v.string(), v.string()),
  t3_code_url: v.string(),
});
export type Settings = v.InferOutput<typeof Settings>;

export type Base = "head" | { thread: ThreadId };

export type Call =
  | { method: "hello"; params: { token: string } }
  | { method: "status" | "threads" | "worktrees" | "settings" }
  | {
      method: "changes";
      params: { around: ThreadId; newest: boolean; limit: number; brief: boolean };
    }
  | { method: "diff"; params: { worktree: WorktreeId; base: Base } }
  | { method: "file"; params: { change: number } }
  | { method: "subscribe"; params: { after: Cursor | null } }
  | { method: "save_settings"; params: Settings };
