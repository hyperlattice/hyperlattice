import * as v from "valibot";

const KEY = "hyperlattice:threads:v1";

/** What a person did with a thread in this app. The agent's own tool knows nothing of it. */
const Marks = v.object({
  title: v.optional(v.string()),
  visitedAt: v.optional(v.nullable(v.string())),
  archivedAt: v.optional(v.nullable(v.string())),
  settledAt: v.optional(v.nullable(v.string())),
  settled: v.optional(v.nullable(v.picklist(["settled", "active"]))),
  snoozedAt: v.optional(v.nullable(v.string())),
  snoozedUntil: v.optional(v.nullable(v.string())),
  pinnedAt: v.optional(v.nullable(v.string())),
  pinOrder: v.optional(v.nullable(v.string())),
  activeOrder: v.optional(v.nullable(v.string())),
  activeOrderAt: v.optional(v.nullable(v.string())),
  tags: v.optional(v.array(v.string())),
});
export type Marks = v.InferOutput<typeof Marks>;

const Stored = v.object({
  /** When this app first ran. Older threads don't count as unread. */
  since: v.string(),
  threads: v.record(v.string(), Marks),
});

function load(): v.InferOutput<typeof Stored> {
  const fresh = { since: new Date().toISOString(), threads: {} };
  try {
    const stored = v.safeParse(Stored, JSON.parse(localStorage.getItem(KEY) ?? "null"));
    return stored.success ? stored.output : fresh;
  } catch {
    return fresh;
  }
}

const state = load();
localStorage.setItem(KEY, JSON.stringify(state));

export const since = state.since;

export function marksOf(thread: string): Marks {
  return state.threads[thread] ?? {};
}

export function mark(thread: string, change: Marks): void {
  state.threads[thread] = { ...state.threads[thread], ...change };
  localStorage.setItem(KEY, JSON.stringify(state));
}
