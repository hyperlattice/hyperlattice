import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import * as v from "valibot";
import { LoopId, MachineId, ThreadId } from "./protocol";

/** What a link can lead to. */
export type Target =
  | { kind: "thread"; machine: MachineId; thread: ThreadId }
  | { kind: "change"; machine: MachineId; thread: ThreadId; seq: number }
  | { kind: "loop"; loop: LoopId }
  | { kind: "warning"; loop: LoopId; warning: string };

/** Everything the main area can show. */
export type Page =
  | Target
  /** A thread's diff, at one file. */
  | { kind: "file"; machine: MachineId; thread: ThreadId; path: string }
  | { kind: "new_loop" }
  | { kind: "inbox" }
  | { kind: "settings"; section: "sharing" | "machines" | null };

export type Go = (page: Page) => void;

const PREFIX = "hyperlattice://open/";
const MAX_LENGTH = 2048;

const Seq = v.pipe(v.string(), v.regex(/^\d{1,16}$/), v.transform(Number), v.safeInteger());

const Path = v.union([
  v.pipe(
    v.strictTuple([v.literal("thread"), MachineId, ThreadId]),
    v.transform(([kind, machine, thread]) => ({ kind, machine, thread })),
  ),
  v.pipe(
    v.strictTuple([v.literal("change"), MachineId, ThreadId, Seq]),
    v.transform(([kind, machine, thread, seq]) => ({ kind, machine, thread, seq })),
  ),
  v.pipe(
    v.strictTuple([v.literal("loop"), LoopId]),
    v.transform(([kind, loop]) => ({ kind, loop })),
  ),
  v.pipe(
    v.strictTuple([v.literal("warning"), LoopId, v.pipe(v.string(), v.nonEmpty())]),
    v.transform(([kind, loop, warning]) => ({ kind, loop, warning })),
  ),
]);

export function linkTo(target: Target) {
  switch (target.kind) {
    case "thread":
      return `${PREFIX}thread/${target.machine}/${target.thread}`;
    case "change":
      return `${PREFIX}change/${target.machine}/${target.thread}/${target.seq}`;
    case "loop":
      return `${PREFIX}loop/${target.loop}`;
    case "warning":
      return `${PREFIX}warning/${target.loop}/${encodeURIComponent(target.warning)}`;
    default: {
      const _exhaustive: never = target;
      return _exhaustive;
    }
  }
}

/** Any web page can open a link, so it only names a place to look at. */
export function parseLink(link: string): Target | null {
  if (link.length > MAX_LENGTH || !link.startsWith(PREFIX)) return null;
  let path: string[];
  try {
    path = link.slice(PREFIX.length).split("/").map(decodeURIComponent);
  } catch {
    return null;
  }
  const target = v.safeParse(Path, path);
  return target.success ? target.output : null;
}

/**
 * Reports each link the operating system hands to the app, first the one that started it.
 * `null` is a link the app doesn't understand.
 */
export function onLink(open: (target: Target | null) => void) {
  let current = true;
  const receive = (link: unknown) => {
    if (current && typeof link === "string") open(parseLink(link));
  };
  const listening = listen("open-link", ({ payload }) => receive(payload));
  listening
    .then(() => (current ? invoke("pending_link").then(receive) : undefined))
    // Without support for links in the shell, everything else still works.
    .catch(() => {});
  return () => {
    current = false;
    listening.then(
      (stop) => stop(),
      () => {},
    );
  };
}
