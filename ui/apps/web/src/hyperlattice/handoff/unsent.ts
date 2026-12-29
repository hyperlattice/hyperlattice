import type { MessageId } from "../talk/talks";

/** What someone wrote to hand a thread off, until it is sent. */
export type Draft = {
  thread: string;
  /** Whom it is for, even when they are gone: it must never go to another person instead. */
  to: string | null;
  note: string;
  /** `null` while it is still the one that was made from the thread. */
  brief: string | null;
  /** Kept when sending fails, so that a second try can't send it twice. */
  attempt: { id: MessageId; key: string } | null;
};

/** Only the latest, so that a stray click or key doesn't lose it. */
let unsent: Draft | null = null;

export const unsentFor = (thread: string) => (unsent?.thread === thread ? unsent : null);

export function keep(draft: Draft) {
  unsent = draft;
}

export function forget(thread: string) {
  if (unsent?.thread === thread) unsent = null;
}
