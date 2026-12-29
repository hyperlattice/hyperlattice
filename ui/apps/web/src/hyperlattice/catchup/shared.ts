import type { ThreadStructure } from "@t3tools/client-runtime/state/models";
import { resolveUserMessagePresentation } from "@t3tools/client-runtime/user-message";
import { upgradeLegacyContextMessage } from "@t3tools/shared/composerContextLegacy";
import { replaceComposerContextReferences } from "@t3tools/shared/composerContextReferences";

type Entry = { at: number; author: string; reply: boolean; text: string };

/** Copy only conversation text. Never serialize the projection or expand context records. */
export function sharedText(messages: ThreadStructure["messages"], host: string) {
  const entries: Entry[] = [];
  let streaming = false;
  for (const message of messages) {
    if (
      message.role === "system" ||
      message.notification ||
      message.scheduledTaskId ||
      message.workflowScript ||
      message.idleCompaction ||
      message.delegatedCompletion ||
      message.senderThreadId ||
      message.linkedSender
    ) {
      continue;
    }
    if (message.streaming) {
      streaming = true;
      continue;
    }
    const reply = message.role === "assistant";
    let author = "Assistant";
    let text = message.text;
    if (!reply) {
      const shown = resolveUserMessagePresentation(message);
      if (message.createdBy !== "user" && !shown.guestName && !message.context?.sender) continue;
      if (shown.attribution !== null && shown.attribution !== "guest") continue;
      author = shown.guestName ?? message.context?.sender?.name ?? host;
      const body = message.context ? shown.text : upgradeLegacyContextMessage(shown.text).text;
      text = replaceComposerContextReferences(body, () => "[context omitted]");
    }
    if (text.trim()) entries.push({ at: message.createdAt.epochMilliseconds, author, reply, text });
  }
  entries.sort((a, b) => a.at - b.at);
  return { entries, streaming };
}

function excerpt(entry: Entry) {
  const text = entry.text.trim().replace(/\s+/gu, " ");
  const clipped =
    text.length > 360 ? text.slice(0, 360).replace(/[\uD800-\uDBFF]$/u, "") + "…" : text;
  return `${entry.author}: ${clipped}`;
}

export function threadDigest(entries: Entry[]) {
  const requests = entries.filter((entry) => !entry.reply);
  const first = requests[0];
  const latest = requests.at(-1);
  const reply = entries.findLast((entry) => entry.reply);
  const lines = [
    `User messages: ${requests.length} · Assistant replies: ${entries.length - requests.length}`,
  ];
  if (first && first !== latest) lines.push(`First loaded request — ${excerpt(first)}`);
  if (latest) lines.push(`Latest request — ${excerpt(latest)}`);
  if (reply) lines.push(`Latest reply — ${excerpt(reply)}`);
  if (latest && (!reply || entries.indexOf(latest) > entries.indexOf(reply))) {
    lines.push("No finished reply loaded after the latest request.");
  }
  return lines.join("\n\n");
}

export function threadFile(summary: string, entries: Entry[], savedAt: Date) {
  const lines = [summary, `Saved locally ${savedAt.toISOString()}`];
  if (entries.length) {
    lines.push("Loaded conversation");
    for (const entry of entries) {
      lines.push(`[${new Date(entry.at).toISOString()}] ${entry.author}\n${entry.text}`);
    }
  }
  return lines.join("\n\n") + "\n";
}
