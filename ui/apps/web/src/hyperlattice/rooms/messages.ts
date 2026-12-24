import type { BotId, RoomMessage } from "@t3tools/contracts";

/** As in talk/order.ts, between people. */
const TOGETHER = 5 * 60_000;

/** Whether a message shows who wrote it. Someone who writes again soon after needs no heading. */
export const heads = (before: RoomMessage | undefined, { from, at }: RoomMessage) =>
  before === undefined ||
  before.from !== from ||
  at - before.at > TOGETHER ||
  new Date(at).toDateString() !== new Date(before.at).toDateString();

/** A reply or a later non-failed call ends an earlier wait. Walk back once for the whole page. */
export function roomEntries(messages: readonly RoomMessage[], bots: readonly BotId[]) {
  const unanswered = new Set(bots);
  let ownerWrote = false;
  const entries = [];
  for (let index = messages.length - 1; index >= 0; index--) {
    const message = messages[index]!;
    const waiting: BotId[] = [];
    for (const { bot, state } of message.calls) {
      if (state === "failed") continue;
      if (unanswered.delete(bot) && state === "called") waiting.push(bot);
    }
    entries.push({
      message,
      headed: heads(messages[index - 1], message),
      waiting,
      held: message.held && !ownerWrote,
    });
    if (message.from === null) ownerWrote = true;
    else unanswered.delete(message.from);
  }
  return entries.reverse();
}
