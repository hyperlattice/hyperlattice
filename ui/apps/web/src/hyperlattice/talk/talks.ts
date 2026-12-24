import { invoke, isTauri } from "@tauri-apps/api/core";
import { useEffect, useState, useSyncExternalStore } from "react";
import * as v from "valibot";

import { describe } from "../links";
import { keepUnchanged } from "./order";

const personId = v.pipe(v.string(), v.brand("PersonId"));
export type PersonId = v.InferOutput<typeof personId>;
const messageId = v.pipe(v.string(), v.brand("MessageId"));
export type MessageId = v.InferOutput<typeof messageId>;

const message = v.object({
  id: messageId,
  /** You wrote it, on one of your devices. */
  mine: v.boolean(),
  /** Markdown. */
  text: v.string(),
  at: v.string(),
  /** The message that started the thread this one is in. */
  reply_to: v.nullable(messageId),
  read: v.boolean(),
  /** One of their devices has it. */
  delivered: v.boolean(),
});
export type Message = v.InferOutput<typeof message>;

const summary = v.object({
  person: v.object({ id: personId, name: v.string() }),
  /** Whether you can send something. */
  connected: v.boolean(),
  last: v.nullable(message),
  unread: v.number(),
  /** The newest unread ones, latest first. */
  fresh: v.array(message),
});
export type Summary = v.InferOutput<typeof summary>;

const talks = v.object({ version: v.number(), talks: v.array(summary) });

/** Oldest first, with the replies right after their message. */
const talk = v.object({ messages: v.array(message), more: v.boolean() });
export type Talk = v.InferOutput<typeof talk>;

/** See `Call` in crates/daemon/src/protocol.rs. */
type Call =
  | { method: "talks"; params: { seen: number | null } }
  | { method: "talk"; params: { person: PersonId; thread: MessageId | null; limit: number } }
  | {
      method: "tell";
      params: { person: PersonId; id: MessageId; text: string; reply_to: MessageId | null };
    }
  | { method: "heard"; params: { messages: MessageId[] } }
  | { method: "end_talk"; params: { person: PersonId } };

const ask = (call: Call) => invoke<unknown>("links", { call });

export const say = {
  /** With the same ID it is sent once, however often this is tried. */
  tell: (person: PersonId, id: MessageId, text: string, replyTo: MessageId | null) =>
    ask({ method: "tell", params: { person, id, text, reply_to: replyTo } }),
  heard: (messages: MessageId[]) => ask({ method: "heard", params: { messages } }),
  /** Deletes a conversation on this device. */
  end: (person: PersonId) => ask({ method: "end_talk", params: { person } }),
};

export const toPersonId = (id: string) => v.parse(personId, id);
export const newMessageId = () => v.parse(messageId, crypto.randomUUID());

type Snapshot = {
  version: number | null;
  /** Latest first. `null` until they are known. */
  talks: readonly Summary[] | null;
};

const RETRY = 5000;
let snapshot: Snapshot = { version: null, talks: null };
let started = false;
const listeners = new Set<() => void>();

/** The daemon answers when there is something new, so messages show up at once. */
async function follow() {
  for (;;) {
    try {
      const next = v.parse(
        talks,
        await ask({ method: "talks", params: { seen: snapshot.version } }),
      );
      if (next.version === snapshot.version) continue;
      snapshot = next;
      for (const listener of listeners) listener();
    } catch {
      // The daemon is starting again. The People section says so if it doesn't come back.
      await new Promise((resolve) => setTimeout(resolve, RETRY));
    }
  }
}

export function subscribeTalks(listener: () => void) {
  listeners.add(listener);
  if (!started && isTauri()) {
    started = true;
    void follow();
  }
  return () => void listeners.delete(listener);
}

export const readTalks = () => snapshot.talks;
export const useTalks = () => useSyncExternalStore(subscribeTalks, readTalks);

/** The newest messages with someone, or one thread. `null` until they are here. */
export function useTalk(person: PersonId, thread: MessageId | null, limit: number) {
  const { version } = useSyncExternalStore(subscribeTalks, () => snapshot);
  const [talked, setTalked] = useState<Talk | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  useEffect(() => {
    let current = true;
    ask({ method: "talk", params: { person, thread, limit } })
      .then((reply) => {
        if (!current) return;
        const next = v.parse(talk, reply);
        setTalked((before) => keepUnchanged(before, next));
        setProblem(null);
      })
      .catch((error: unknown) => current && setProblem(describe(error)));
    return () => {
      current = false;
    };
  }, [person, thread, limit, version]);
  return { talk: talked, problem };
}
