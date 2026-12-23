import type { AnyRouter } from "@tanstack/react-router";
import type { Room } from "@t3tools/contracts";

import { toastManager } from "../../components/ui/toast";
import { hasDesktopNotifications } from "../../threadNotifications";
import { getClientSettings } from "../../hooks/useSettings";
import { readRooms, roomPath, subscribeRooms } from "../rooms/rooms";
import { preview, talkPath } from "./order";
import { readTalks, subscribeTalks, type Summary } from "./talks";

const LENGTH = 140;

/** What came in since `before`, latest first. */
export function arrivals(before: ReadonlySet<string>, talks: readonly Summary[]) {
  return talks.flatMap(({ person, fresh }) => {
    const messages = fresh.filter(({ id }) => !before.has(id));
    const [latest] = messages;
    return latest ? [{ person, latest, count: messages.length }] : [];
  });
}

/** Group chats in which a bot wrote something since `before`. */
export const roomArrivals = (before: ReadonlySet<string>, rooms: readonly Room[]) =>
  rooms.flatMap(({ id, name, last, unread }) =>
    last && last.from !== null && unread > 0 && !before.has(last.id)
      ? [{ id, title: last.name === name ? name : `${last.name} in ${name}`, latest: last }]
      : [],
  );

type News = {
  title: string;
  /** Markdown. */
  text: string;
  path: string;
  /** What the page at this path has open, if it shows the message. */
  shownBy: (search: Record<string, string | undefined>) => boolean;
};

/** Tells of new messages, wherever you are in the app or outside of it. */
export function startTalkNotifications(router: AnyRouter): () => void {
  const stops = [
    follow(router, subscribeTalks, () => {
      const talks = readTalks();
      return (
        talks && {
          ids: talks.flatMap(({ fresh }) => fresh.map(({ id }) => id)),
          since: (before) =>
            arrivals(before, talks).map(({ person, latest: { text, reply_to }, count }) => ({
              title: count > 1 ? `${count} messages from ${person.name}` : person.name,
              text,
              path: talkPath(person.id, reply_to),
              shownBy: (open) =>
                open.with === person.id && (reply_to === null || reply_to === open.thread),
            })),
        }
      );
    }),
    follow(router, subscribeRooms, () => {
      const rooms = readRooms()?.rooms;
      return rooms
        ? {
            ids: rooms.flatMap(({ last }) => last?.id ?? []),
            since: (before) =>
              roomArrivals(before, rooms).map(({ id, title, latest }) => ({
                title,
                text: latest.text,
                path: roomPath(id),
                shownBy: (open) => open.room === id,
              })),
          }
        : null;
    }),
  ];
  return () => stops.forEach((stop) => stop());
}

function follow(
  router: AnyRouter,
  subscribe: (listener: () => void) => () => void,
  /** `null` until it is known. */
  read: () => { ids: string[]; since: (before: ReadonlySet<string>) => News[] } | null,
) {
  let known: Set<string> | null = null;
  return subscribe(() => {
    const now = read();
    if (!now) return;
    const before = known;
    known = new Set([...(before ?? []), ...now.ids]);
    // What waited while the app was closed shows in the sidebar.
    if (before === null) return;
    for (const news of now.since(before)) tell(router, news);
  });
}

function tell(router: AnyRouter, { title, text, path, shownBy }: News) {
  const here = document.visibilityState === "visible" && document.hasFocus();
  const { pathname, search } = router.state.location;
  if (here && pathname === "/messages" && shownBy(search)) return;
  const body = preview(text).slice(0, LENGTH);
  const show = () => router.history.push(path);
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
