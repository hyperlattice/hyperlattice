/**
 * The threads that a guest has started or written in. Their agents get none of the app's own tools:
 * those reach every thread and project here, and the agent would use them on the guest's behalf.
 */
import type { ThreadId } from "@t3tools/contracts";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Read on every tool call, so it must not wait for a fiber.
import * as NodeFS from "node:fs";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- See above.
import * as NodePath from "node:path";

const FILE = "guest-threads.json";
const decode = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Array(Schema.String)));
const byFolder = new Map<string, Set<string>>();

function load(baseDir: string): Set<string> {
  const known = byFolder.get(baseDir);
  if (known !== undefined) return known;
  const file = NodePath.join(baseDir, FILE);
  const read = NodeFS.existsSync(file) ? decode(NodeFS.readFileSync(file, "utf8")) : Option.some([]);
  if (Option.isNone(read)) throw new Error(`${file} can't be read.`);
  const threads = new Set(read.value);
  byFolder.set(baseDir, threads);
  return threads;
}

export const hasGuest = (baseDir: string, thread: ThreadId) => load(baseDir).has(thread);

/** Must succeed before the agent sees a word of the guest's. */
export function noteGuest(baseDir: string, thread: ThreadId): void {
  const threads = load(baseDir);
  if (threads.has(thread)) return;
  const file = NodePath.join(baseDir, FILE);
  NodeFS.writeFileSync(`${file}.new`, JSON.stringify([...threads, thread]));
  NodeFS.renameSync(`${file}.new`, file);
  threads.add(thread);
}
