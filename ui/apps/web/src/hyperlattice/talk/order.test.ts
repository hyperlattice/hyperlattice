import { describe, expect, it } from "vite-plus/test";

import { arrivals } from "./notify";
import { dayOf, entriesOf, keepUnchanged, preview, talkPath } from "./order";
import type { Message, MessageId, Summary } from "./talks";

const message = (id: string, minute: number, rest: Partial<Message> = {}) =>
  ({
    id,
    mine: false,
    text: id,
    at: new Date(2026, 11, 22, 12, minute).toISOString(),
    reply_to: null,
    read: true,
    delivered: true,
    ...rest,
  }) as Message;

const heads = (list: Message[], newFrom: string | null = null) =>
  entriesOf(list, newFrom as MessageId | null)
    .filter((entry) => entry.heads)
    .map((entry) => entry.message.id);

describe("entriesOf", () => {
  it("names the writer again after someone else, a pause, or where the new ones start", () => {
    const list = [
      message("a", 0),
      message("b", 1),
      message("c", 2, { mine: true }),
      message("d", 3, { mine: true }),
      message("e", 20, { mine: true }),
    ];
    expect(heads(list)).toEqual(["a", "c", "e"]);
    expect(heads(list, "b")).toEqual(["a", "b", "c", "e"]);
  });

  it("puts replies under their message, and shows those without one", () => {
    const lost = message("lost", 3, { reply_to: "gone" as MessageId });
    const entries = entriesOf(
      [message("a", 0), message("r", 9, { reply_to: "a" as MessageId }), message("b", 1), lost],
      null,
    );
    expect(entries.map((entry) => [entry.message.id, entry.replies.length])).toEqual([
      ["a", 1],
      ["b", 0],
      ["lost", 0],
    ]);
  });
});

it("reads markdown as one line of text", () => {
  expect(preview("## Look\n\n- **this** [thread](hyperlattice://open/threads/a/b) `now`")).toBe(
    "Look - this thread now",
  );
});

it("says which day it was", () => {
  const now = new Date(2026, 11, 22, 0, 5);
  expect(dayOf(new Date(2026, 11, 22, 0, 1).toISOString(), now)).toBe("Today");
  expect(dayOf(new Date(2026, 11, 21, 23, 59).toISOString(), now)).toBe("Yesterday");
  for (const date of [new Date(2025, 0, 2, 0, 1), new Date(2026, 6, 2, 23, 59)]) {
    expect(dayOf(date.toISOString(), now)).toBe(
      date.toLocaleDateString(undefined, {
        month: "short",
        day: "numeric",
        ...(date.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }),
      }),
    );
  }
  expect(dayOf("invalid", now)).toBe("Invalid Date");
});

it("leads to a thread", () => {
  expect(talkPath("p", "m" as MessageId)).toBe("/messages?with=p&thread=m");
  expect(talkPath("p")).toBe("/messages?with=p");
});

it("tells of each person's new messages once", () => {
  const fresh = [message("new", 2), message("known", 1)];
  const talks = [
    { person: { id: "sam", name: "Sam" }, fresh },
    { person: { id: "ana", name: "Ana" }, fresh: [message("old", 0)] },
  ] as unknown as Summary[];
  expect(arrivals(new Set(["known", "old"]), talks)).toEqual([
    { person: talks[0]?.person, latest: fresh[0], count: 1 },
  ]);
});

it("keeps what did not change when a conversation is loaded again", () => {
  const load = (...list: Message[]) => ({ messages: list, more: false });
  const before = load(message("a", 0), message("b", 1, { read: false }));
  expect(keepUnchanged(null, before)).toBe(before);
  expect(keepUnchanged(before, load(message("a", 0), message("b", 1, { read: false })))).toBe(
    before,
  );
  const after = keepUnchanged(before, load(message("a", 0), message("b", 1), message("c", 2)));
  expect(after.messages[0]).toBe(before.messages[0]);
  expect(after.messages.map(({ id, read }) => [id, read])).toEqual([
    ["a", true],
    ["b", true],
    ["c", true],
  ]);
  expect(keepUnchanged(before, { ...before, more: true }).more).toBe(true);
  expect(keepUnchanged(before, load(message("b", 1, { read: false }))).messages).toHaveLength(1);
});

it("reuses shifted room messages while updating nested calls", () => {
  const roomMessage = (id: string, state = "called") => ({
    id,
    calls: [{ bot: "helper", state }],
  });
  const before = { messages: [roomMessage("a"), roomMessage("b")], more: true };
  const after = keepUnchanged(before, {
    messages: [roomMessage("older"), roomMessage("a"), roomMessage("b", "failed")],
    more: false,
  });
  expect(after.messages[1]).toBe(before.messages[0]);
  expect(after.messages[2]?.calls[0]?.state).toBe("failed");
  expect(after.more).toBe(false);
});

it("detects removed and replaced fields even when the message ID stays the same", () => {
  const before = { messages: [{ id: "a", read: true }], more: false };
  const after = { messages: [{ id: "a", held: true }], more: false };
  expect(keepUnchanged<typeof before | typeof after>(before, after)).toEqual(after);
});
