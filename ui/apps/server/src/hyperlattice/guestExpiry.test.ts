import {
  CommandId,
  GUEST_SHARE_TTL_MS,
  GuestMessageId,
  GuestShareId,
  type OrchestrationV2AppThread,
  ThreadId,
} from "@t3tools/contracts";
import * as DateTime from "effect/DateTime";
import * as Result from "effect/Result";
import { expect, it } from "vite-plus/test";
import { decideGuestShareCommand, type GuestShareCommand } from "../orchestration-v2/GuestShareDecider.ts";

it("joining late does not restart the half hour or permit a second redemption", () => {
  const start = Date.UTC(2026, 11, 29, 12);
  const end = start + 30 * 60_000;
  const ids = {
    threadId: ThreadId.make("thread"),
    commandId: CommandId.make("command"),
    shareId: GuestShareId.make("link"),
  };
  const decide = (thread: OrchestrationV2AppThread, command: GuestShareCommand, at: number) =>
    decideGuestShareCommand({ thread, command, now: DateTime.makeUnsafe(at) });
  const blank = { archivedAt: null, deletedAt: null } as OrchestrationV2AppThread;
  const opened = Result.getOrThrow(decide(blank, {
    ...ids, type: "thread.guest-share.open", host: "host.example",
    expiresAt: new Date(start + GUEST_SHARE_TTL_MS).toISOString(),
  }, start));
  const join = { ...ids, type: "thread.guest-share.redeem", guestName: "Lee" } as const;
  const guest = Result.getOrThrow(decide(opened, join, end - 2));
  expect(Result.isFailure(decide(guest, join, end - 1))).toBe(true);
  expect(Result.isFailure(decide(opened, join, end))).toBe(true);
  const propose = {
    ...ids, type: "thread.guest-message.submit", guestMessageId: GuestMessageId.make("note"),
    text: "Review this change",
  } as const;
  expect(Result.isSuccess(decide(guest, propose, end - 1))).toBe(true);
  expect(Result.isFailure(decide(guest, propose, end))).toBe(true);
});
