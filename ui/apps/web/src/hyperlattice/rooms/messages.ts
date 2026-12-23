import type { BotId, RoomMessage } from "@t3tools/contracts";

/** As in talk/order.ts, between people. */
const TOGETHER = 5 * 60_000;

/** Whether a message shows who wrote it. Someone who writes again soon after needs no heading. */
export const heads = (before: RoomMessage | undefined, { from, at }: RoomMessage) =>
  before === undefined ||
  before.from !== from ||
  at - before.at > TOGETHER ||
  new Date(at).toDateString() !== new Date(before.at).toDateString();

/** The bots in the chat that got this message and wrote nothing since. A later call replaces it. */
export const waitingFor = (
  { calls }: RoomMessage,
  later: readonly RoomMessage[],
  bots: readonly BotId[],
) =>
  calls.flatMap(({ bot, state }) =>
    state === "called" &&
    bots.includes(bot) &&
    !later.some(
      (message) =>
        message.from === bot ||
        message.calls.some((call) => call.bot === bot && call.state !== "failed"),
    )
      ? [bot]
      : [],
  );
