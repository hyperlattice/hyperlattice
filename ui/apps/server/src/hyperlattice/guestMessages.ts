/**
 * Which guest sent a message. A message may wait in a queue, and names its thread and branch, long
 * after the request that brought it was checked.
 */
import type { MessageId, ModelSelection, ThreadId } from "@t3tools/contracts";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Read while a request is checked, so it must not wait for a fiber.
import * as NodeFS from "node:fs";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- See above.
import * as NodePath from "node:path";
import { sharedAi } from "./sharedAi.ts";

const FILE = "guest-messages.json";
const Note = Schema.Struct({
  thread: Schema.String,
  link: Schema.String,
  /** In milliseconds. */
  at: Schema.Number,
});
type Note = typeof Note.Type;
const decode = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Record(Schema.String, Note)),
);
const byFolder = new Map<string, ReadonlyMap<string, Note>>();

export function guestMessages(baseDir: string): ReadonlyMap<string, Note> {
  const known = byFolder.get(baseDir);
  if (known !== undefined) return known;
  const file = NodePath.join(baseDir, FILE);
  const read = decode(NodeFS.existsSync(file) ? NodeFS.readFileSync(file, "utf8") : "{}");
  if (Option.isNone(read)) throw new Error(`${file} can't be read.`);
  const notes = new Map<string, Note>(Object.entries(read.value));
  byFolder.set(baseDir, notes);
  return notes;
}

function save(baseDir: string, notes: ReadonlyMap<string, Note>) {
  const file = NodePath.join(baseDir, FILE);
  NodeFS.writeFileSync(`${file}.new`, JSON.stringify(Object.fromEntries(notes)));
  NodeFS.renameSync(`${file}.new`, file);
  byFolder.set(baseDir, notes);
}

/** Must succeed before the message is sent. */
export function noteMessage(baseDir: string, message: MessageId, thread: ThreadId, link: string) {
  const notes = new Map(guestMessages(baseDir));
  save(baseDir, notes.set(message, { thread, link, at: Date.now() }));
}

export function forgetMessages(baseDir: string, messages: ReadonlyArray<string>) {
  if (messages.length === 0) return;
  const notes = new Map(guestMessages(baseDir));
  for (const message of messages) notes.delete(message);
  save(baseDir, notes);
}

/**
 * The AI that names a thread and its branch. The owner's choice for that may not be shared with a
 * guest who wrote in the thread. Then the thread's own AI does it, or none.
 */
export function namingAi(
  baseDir: string,
  thread: { readonly id: ThreadId; readonly modelSelection: ModelSelection },
  preferred: ModelSelection,
): ModelSelection | null {
  const links = new Set<string>();
  for (const note of guestMessages(baseDir).values()) {
    if (note.thread === thread.id) links.add(note.link);
  }
  const allowed = [...links].map((link) => sharedAi(baseDir, link));
  const choices = [preferred, thread.modelSelection];
  return choices.find((ai) => allowed.every((list) => list.has(ai.instanceId))) ?? null;
}
