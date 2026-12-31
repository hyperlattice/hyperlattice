import type { ContextMenuItem, ScopedThreadRef } from "@t3tools/contracts";

import { readThreadShell } from "../../../state/entities";
import { botThreadKey, isBot, pinBot, unpinBot } from "./bots";

const MAKE_BOT = "hyperlattice-make-bot";
const REMOVE_BOT = "hyperlattice-remove-bot";

function keyOf(ref: ScopedThreadRef): string {
  return botThreadKey(ref.environmentId, ref.threadId);
}

/** Make bot / Remove bot, like Hand off. Nothing until the thread has loaded. */
export function botMenu<T extends string>(ref: ScopedThreadRef): ContextMenuItem<T>[] {
  const thread = readThreadShell(ref);
  if (!thread) return [];
  if (isBot(keyOf(ref))) {
    return [{ id: REMOVE_BOT as T, label: "Remove bot", separatorBefore: true }];
  }
  return [{ id: MAKE_BOT as T, label: "Make bot", separatorBefore: true }];
}

/** Whether it was the entry above, which then pins or unpins the thread. */
export function chooseBot(id: string, ref: ScopedThreadRef): boolean {
  const key = keyOf(ref);
  if (id === MAKE_BOT) {
    const thread = readThreadShell(ref);
    pinBot(key, { name: thread?.title.trim() || "Bot" });
    return true;
  }
  if (id === REMOVE_BOT) {
    unpinBot(key);
    return true;
  }
  return false;
}
