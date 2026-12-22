import type { AnyRouter } from "@tanstack/react-router";

import { toastManager } from "../../components/ui/toast";
import { hasDesktopNotifications } from "../../threadNotifications";
import { getClientSettings } from "../../hooks/useSettings";
import { preview, talkPath } from "./order";
import { type Message, readTalks, subscribeTalks, type Summary } from "./talks";

const LENGTH = 140;

/** What came in since `before`, latest first. */
export function arrivals(before: ReadonlySet<string>, talks: readonly Summary[]) {
  return talks.flatMap(({ person, fresh }) => {
    const messages = fresh.filter(({ id }) => !before.has(id));
    const [latest] = messages;
    return latest ? [{ person, latest, count: messages.length }] : [];
  });
}

/** Tells of new messages, wherever you are in the app or outside of it. */
export function startTalkNotifications(router: AnyRouter): () => void {
  let known: Set<string> | null = null;
  const isOpen = (person: string, { reply_to }: Message) => {
    const { pathname, search } = router.state.location;
    const { with: other, thread } = search as { with?: string; thread?: string };
    return (
      pathname === "/messages" && other === person && (reply_to === null || reply_to === thread)
    );
  };
  const stop = subscribeTalks(() => {
    const talks = readTalks();
    if (!talks) return;
    const before = known;
    known = new Set([
      ...(before ?? []),
      ...talks.flatMap(({ fresh }) => fresh.map(({ id }) => id)),
    ]);
    // What waited while the app was closed shows in the sidebar.
    if (before === null) return;
    for (const { person, latest, count } of arrivals(before, talks)) {
      const here = document.visibilityState === "visible" && document.hasFocus();
      if (here && isOpen(person.id, latest)) continue;
      const title = count > 1 ? `${count} messages from ${person.name}` : person.name;
      const body = preview(latest.text).slice(0, LENGTH);
      const show = () => router.history.push(talkPath(person.id, latest.reply_to));
      if (here) {
        const toast = toastManager.add({
          type: "info",
          title,
          description: body,
          data: { hideCopyButton: true },
          actionProps: {
            children: "Open",
            onClick: () => {
              toastManager.close(toast);
              show();
            },
          },
        });
      } else if (
        hasDesktopNotifications(getClientSettings().notificationMode) &&
        typeof Notification !== "undefined" &&
        Notification.permission === "granted"
      ) {
        const notification = new Notification(title, { body, silent: true });
        notification.addEventListener("click", () => {
          notification.close();
          window.focus();
          show();
        });
      }
    }
  });
  return stop;
}
