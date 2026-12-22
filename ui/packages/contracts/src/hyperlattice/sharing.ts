/** Which threads someone else sees. The daemon writes the choices, by the ID of their link. */
import * as Schema from "effect/Schema";

export const ProjectShare = Schema.Struct({
  /** ISO time. Threads from before it stay hidden, unless `past` or `show` says otherwise. */
  since: Schema.String,
  past: Schema.Boolean,
  show: Schema.Array(Schema.String),
  hide: Schema.Array(Schema.String),
});
export type ProjectShare = typeof ProjectShare.Type;
export type Shares = Readonly<Record<string, ProjectShare>>;

export interface ShareableThread {
  readonly id: string;
  readonly project: string;
  /** In milliseconds. */
  readonly created: number;
  /** The thread that this one continues or works for, and whose content it may repeat. */
  readonly parent: string | null;
}

const DEEPEST = 32;

/** A thread that came out of a hidden one stays hidden too, until it is shown itself. */
export function seesThread(
  shares: Shares,
  thread: ShareableThread,
  find: (id: string) => ShareableThread | undefined,
  depth = 0,
): boolean {
  const share = Object.hasOwn(shares, thread.project) ? shares[thread.project] : undefined;
  if (share === undefined || share.hide.includes(thread.id)) return false;
  if (share.show.includes(thread.id)) return true;
  if (thread.parent !== null) {
    if (share.hide.includes(thread.parent)) return false;
    const parent = depth < DEEPEST ? find(thread.parent) : undefined;
    return parent ? seesThread(shares, parent, find, depth + 1) : share.past;
  }
  return share.past || thread.created >= Date.parse(share.since);
}
