/**
 * The daemon's wire format. Mirrors `hl_core::{observe, loops}` and `hl_daemon::protocol`,
 * apart from the calls that only peers and agents make.
 */
import * as v from "valibot";

/** Many IDs are hashes in the form of a UUID, without its version digits. */
const ID = /^[\da-f]{8}(-[\da-f]{4}){3}-[\da-f]{12}$/;

const uuid = <const Name extends string>(name: Name) =>
  v.pipe(v.string(), v.regex(ID), v.brand(name));

export const MachineId = uuid("MachineId");
export const ThreadId = uuid("ThreadId");
export const WorktreeId = uuid("WorktreeId");
const RepoId = uuid("RepoId");
export const LoopId = uuid("LoopId");
const ClaimId = uuid("ClaimId");
export const PostId = uuid("PostId");
export type MachineId = v.InferOutput<typeof MachineId>;
export type ThreadId = v.InferOutput<typeof ThreadId>;
export type WorktreeId = v.InferOutput<typeof WorktreeId>;
export type RepoId = v.InferOutput<typeof RepoId>;
export type LoopId = v.InferOutput<typeof LoopId>;
export type ClaimId = v.InferOutput<typeof ClaimId>;
export type PostId = v.InferOutput<typeof PostId>;

export const Tool = v.picklist(["t3_code", "claude_code", "codex", "cursor", "devin", "pi"]);
export type Tool = v.InferOutput<typeof Tool>;

export const Machine = v.object({
  id: MachineId,
  name: v.string(),
  /** The person who uses it, if they gave a name. */
  owner: v.nullable(v.string()),
  online: v.boolean(),
  /** `null` for this machine. */
  last_seen: v.nullable(v.string()),
  /** What can be started on it. */
  agents: v.optional(v.array(Tool), []),
});
export type Machine = v.InferOutput<typeof Machine>;

const ThreadState = v.picklist(["working", "blocked", "idle"]);
export type ThreadState = v.InferOutput<typeof ThreadState>;

export const Thread = v.object({
  id: ThreadId,
  machine: MachineId,
  tool: Tool,
  /** The agent inside a tool that runs others, as T3 Code does. */
  agent: v.optional(v.nullable(Tool), null),
  title: v.string(),
  state: ThreadState,
  /** `null` on another person's machine. */
  cwd: v.nullable(v.string()),
  worktrees: v.array(WorktreeId),
  updated_at: v.string(),
});
export type Thread = v.InferOutput<typeof Thread>;

const Repo = v.object({ id: RepoId, name: v.string() });
export type Repo = v.InferOutput<typeof Repo>;

export const Worktree = v.object({
  id: WorktreeId,
  machine: MachineId,
  repo: Repo,
  /** `null` on another person's machine. */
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
  /** `loop_changed` says when to read a loop again, so its operations are not read here. */
  v.object({ ...stamp, type: v.literal("loop") }),
]);
/** Sequence numbers are only unique on the machine that logged the event. */
export type Event = v.InferOutput<typeof Event>;

const Role = v.picklist(["viewer", "participant", "editor", "admin"]);
export type Role = v.InferOutput<typeof Role>;

const Member = v.object({ machine: MachineId, name: v.string(), role: Role });
export type Member = v.InferOutput<typeof Member>;

const Claim = v.object({
  id: ClaimId,
  thread: ThreadId,
  machine: MachineId,
  globs: v.array(v.string()),
  note: v.string(),
  expires_at: v.string(),
});
export type Claim = v.InferOutput<typeof Claim>;

/** Loose, because a person can read exactly what their machine sent. */
export const Digest = v.looseObject({
  thread: ThreadId,
  title: v.string(),
  goal: v.string(),
  plan: v.array(v.string()),
  files: v.array(v.string()),
  /** Written by the agent itself, if it posted one. */
  summary: v.nullable(v.string()),
  updated_at: v.string(),
});
export type Digest = v.InferOutput<typeof Digest>;

const Mention = v.union([v.object({ person: MachineId }), v.object({ thread: ThreadId })]);
export type Mention = v.InferOutput<typeof Mention>;

const Post = v.object({
  id: PostId,
  machine: MachineId,
  /** The agent thread that wrote it. `null` means a person did. */
  thread: v.nullable(ThreadId),
  text: v.string(),
  /** Empty means everyone. */
  to: v.array(Mention),
  at: v.string(),
});
export type Post = v.InferOutput<typeof Post>;

const ActivityKind = v.picklist(["reading", "writing", "next"]);
export type ActivityKind = v.InferOutput<typeof ActivityKind>;

const Presence = v.object({
  thread: ThreadId,
  path: v.string(),
  kind: ActivityKind,
  at: v.string(),
});
export type Presence = v.InferOutput<typeof Presence>;

const Severity = v.picklist(["low", "medium", "high"]);
export type Severity = v.InferOutput<typeof Severity>;

const Warning = v.object({
  id: v.string(),
  kind: v.picklist(["lines", "file", "claim", "read"]),
  severity: Severity,
  path: v.string(),
  /** The thread that is changing the file. */
  thread: ThreadId,
  /** The thread it collides with. */
  other: ThreadId,
  at: v.string(),
});
export type Warning = v.InferOutput<typeof Warning>;

export const LoopView = v.object({
  id: LoopId,
  repo: RepoId,
  name: v.string(),
  brief: v.string(),
  members: v.array(Member),
  /** This machine's role. `null` once it has been removed. */
  role: v.nullable(Role),
  /** Whether this machine takes part. Until then the loop does nothing here. */
  joined: v.boolean(),
  trusted: v.boolean(),
  claims: v.array(Claim),
  digests: v.array(Digest),
  posts: v.array(Post),
  presence: v.array(Presence),
  warnings: v.array(Warning),
});
export type LoopView = v.InferOutput<typeof LoopView>;

/** The changes to a loop that a person can make. Agents make the others. */
export type LoopAction =
  | { do: "create"; repo: RepoId; name: string; brief: string }
  | { do: "edit"; name: string | null; brief: string | null }
  | ({ do: "set_member" } & Member)
  | { do: "remove_member"; machine: MachineId }
  | { do: "release"; claim: ClaimId }
  | ({ do: "post" } & Post);

export const Pending = v.object({ loop_id: LoopId, post: Post });
export type Pending = v.InferOutput<typeof Pending>;

export const HubStatus = v.object({
  address: v.string(),
  organization: v.string(),
  connected: v.boolean(),
});
export type HubStatus = v.InferOutput<typeof HubStatus>;

export const Invitation = v.object({
  code: v.string(),
  /** Where the other machine can reach this one, best first. */
  addresses: v.array(v.string()),
  expires_at: v.string(),
});
export type Invitation = v.InferOutput<typeof Invitation>;

export const Forked = v.object({
  package: v.string(),
  /** What the package leaves out, such as binary files and hidden lines. */
  missing: v.array(v.string()),
  /** Restores the thread into a new worktree and says how to start a tool there. */
  command: v.string(),
});
export type Forked = v.InferOutput<typeof Forked>;

const Outcome = v.picklist(["Pending", "InProgress", "Completed", "Failed"]);
export type ToolStatus = v.InferOutput<typeof Outcome>;

const ToolKind = v.picklist([
  "Read",
  "Edit",
  "Delete",
  "Move",
  "Search",
  "Execute",
  "Think",
  "Fetch",
  "SwitchMode",
  "Other",
]);
export type ToolKind = v.InferOutput<typeof ToolKind>;

const ToolFile = v.object({
  path: v.string(),
  added: v.number(),
  removed: v.number(),
  /** Empty in another person's chat. */
  hunks: v.array(Hunk),
});
export type ToolFile = v.InferOutput<typeof ToolFile>;

const PlanStep = v.object({
  content: v.string(),
  status: v.picklist(["Pending", "InProgress", "Completed"]),
});
export type PlanStep = v.InferOutput<typeof PlanStep>;

const seq = v.number();
/** `seq` is the item's place in the session log. */
export const ChatItem = v.variant("kind", [
  v.object({ kind: v.literal("user"), seq, text: v.string() }),
  v.object({ kind: v.literal("text"), seq, text: v.string() }),
  v.object({ kind: v.literal("thought"), seq, text: v.string() }),
  v.object({
    kind: v.literal("tool"),
    seq,
    tool: ToolKind,
    status: Outcome,
    name: v.string(),
    about: v.string(),
    output: v.string(),
    files: v.array(ToolFile),
  }),
  v.object({ kind: v.literal("plan"), seq, steps: v.array(PlanStep) }),
  v.object({ kind: v.literal("question"), seq, text: v.string(), detail: v.string() }),
  v.object({ kind: v.literal("note"), seq, text: v.string(), failed: v.boolean() }),
]);
export type ChatItem = v.InferOutput<typeof ChatItem>;

/** A message to an agent from someone who doesn't own its thread. */
export const GuestMessage = v.object({
  id: v.string(),
  thread: ThreadId,
  machine: MachineId,
  name: v.string(),
  text: v.string(),
  at: v.string(),
});
export type GuestMessage = v.InferOutput<typeof GuestMessage>;

/** What happens to a message written in a chat. */
const Reach = v.picklist(["t3_code", "resume", "approval", "none"]);
export type Reach = v.InferOutput<typeof Reach>;

/** One message from a person and the work it started. */
const Turn = v.object({
  /** The message's `seq`. */
  seq: v.number(),
  at: v.string(),
  /** When the log last grew because of it. */
  until: v.string(),
  model: v.nullable(v.string()),
});
export type Turn = v.InferOutput<typeof Turn>;

export const Chat = v.object({
  version: v.string(),
  /** Empty for tools whose logs don't say when things happened. */
  turns: v.optional(v.array(Turn), []),
  /** `null` when the app already has this version. */
  items: v.nullable(v.array(ChatItem)),
  /** The log has older entries than were asked for. */
  earlier: v.boolean(),
  /** Whether others may read and write in it. */
  open: v.boolean(),
  /** The other people who have it on screen. */
  viewers: v.array(v.string()),
  /** Messages that wait for the owner. A guest only sees their own. */
  waiting: v.array(GuestMessage),
  reach: Reach,
  sending: v.boolean(),
  problem: v.nullable(v.string()),
});
export type Chat = v.InferOutput<typeof Chat>;

const Cursor = v.object({ log: v.string(), seq: v.number() });
export type Cursor = v.InferOutput<typeof Cursor>;

export const Answer = v.union([
  v.object({ reply: v.object({ id: v.number(), result: v.unknown() }) }),
  v.object({ error: v.object({ id: v.number(), message: v.string() }) }),
]);

const Freedom = v.picklist(["read", "edit", "full"]);
export type Freedom = v.InferOutput<typeof Freedom>;

const NewThread = v.object({
  /** Chosen here, so that asking twice doesn't start two. */
  id: v.string(),
  worktree: WorktreeId,
  agent: Tool,
  model: v.nullable(v.string()),
  freedom: Freedom,
  open: v.boolean(),
  text: v.string(),
});
export type NewThread = v.InferOutput<typeof NewThread>;

/** Someone else wants to start a thread on this machine. */
export const ThreadRequest = v.object({
  machine: MachineId,
  name: v.string(),
  at: v.string(),
  thread: NewThread,
});
export type ThreadRequest = v.InferOutput<typeof ThreadRequest>;

export const Beginning = v.variant("state", [
  v.object({ state: v.picklist(["waiting", "starting", "declined"]) }),
  v.object({ state: v.literal("started"), thread: ThreadId }),
  v.object({ state: v.literal("failed"), problem: v.string() }),
]);
export type Beginning = v.InferOutput<typeof Beginning>;

/** What the daemon sends without being asked. */
export const Push = v.union([
  v.object({ event: Event }),
  v.object({ reset: Cursor }),
  v.object({ peer_event: v.object({ machine: MachineId, event: Event }) }),
  v.object({ machine: Machine }),
  v.object({ forgotten: MachineId }),
  v.object({ loop_changed: LoopId }),
  v.object({ waiting: v.array(GuestMessage) }),
  v.object({ requests: v.array(ThreadRequest) }),
]);
export type Push = v.InferOutput<typeof Push>;

export const Status = v.object({
  machine: Machine,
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
  person: v.nullable(v.string()),
  accept_peers: v.boolean(),
  /** Searches each loop may make per month. */
  search_budget: v.number(),
  changelogs: v.boolean(),
  paused: v.boolean(),
  deny: v.array(v.string()),
  sharing: v.record(v.string(), Sharing),
  /** Threads whose chats others may join. */
  open_chats: v.array(v.string()),
  /** Machines whose people may start threads and write here without asking. */
  welcome: v.optional(v.array(v.string()), []),
  environments: v.record(v.string(), v.string()),
  t3_code_url: v.string(),
});
export type Settings = v.InferOutput<typeof Settings>;

export type Base = "head" | "branch" | { thread: ThreadId };

type HubManagement =
  | { create: { address: string; name: string; token: string | null } }
  | { invite: { grant: "machine" | { person: Role } } }
  | "members"
  | { role: { person: string; role: Role } }
  | { remove: { person: string } }
  | { remove_machine: { machine: MachineId } };

/** Unit variants have no `params`. */
export type Call =
  | { method: "hello"; params: { token: string } }
  | { method: "status" | "threads" | "worktrees" | "settings" | "machines" }
  | {
      method: "changes";
      params: {
        machine: MachineId;
        around: ThreadId;
        newest: boolean;
        limit: number;
        brief: boolean;
      };
    }
  | { method: "diff"; params: { machine: MachineId; worktree: WorktreeId; base: Base } }
  | { method: "file"; params: { machine: MachineId; change: number } }
  | {
      method: "chat";
      params: { machine: MachineId; thread: ThreadId; known: string | null; limit: number };
    }
  | { method: "say"; params: { machine: MachineId; thread: ThreadId; text: string } }
  | { method: "begin"; params: { machine: MachineId; thread: NewThread } }
  | { method: "begun"; params: { machine: MachineId; id: string } }
  | { method: "waiting" | "requests" }
  | { method: "answer_request"; params: { id: string; approve: boolean } }
  | { method: "admit"; params: { message: string; approve: boolean } }
  | { method: "subscribe"; params: { after: Cursor | null } }
  | { method: "save_settings"; params: Settings }
  | { method: "invite" }
  | { method: "join"; params: { address: string; code: string } }
  | { method: "unpair"; params: { machine: MachineId } }
  | { method: "fork"; params: { thread: ThreadId } }
  | { method: "loops" | "inbox" }
  | { method: "act"; params: { request: string; loop_id: LoopId; action: LoopAction } }
  | { method: "join_loop" | "sent_digests"; params: { loop_id: LoopId } }
  | { method: "decide"; params: { post: PostId; approve: boolean } }
  | { method: "trust"; params: { loop_id: LoopId; trusted: boolean } }
  | { method: "set_search_key"; params: { key: string } }
  | { method: "hub" | "leave_hub" }
  | { method: "manage_hub"; params: { request: HubManagement } }
  | { method: "join_hub"; params: { link: string } };
