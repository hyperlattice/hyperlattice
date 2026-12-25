import {
  BotId,
  PoolError,
  type Room,
  type RoomAction,
  type RoomBot,
  RoomId,
  RoomMessageId,
  RoomPage,
  Rooms,
} from "@t3tools/contracts";
import { isTauri } from "@tauri-apps/api/core";
import * as Schema from "effect/Schema";
import { useEffect, useState, useSyncExternalStore } from "react";

import { readPrimaryEnvironmentId } from "../../state/environments";
import { readPreparedConnection } from "../../state/session";
import { roomsRequest } from "../access";
import { describe } from "../links";
import { keepUnchanged } from "../talk/order";

/** The group chats of this computer. Its server keeps them and talks to the bots. */
async function ask(path: string, body?: RoomAction) {
  const here = readPrimaryEnvironmentId();
  if (here === null) throw new Error("Hyperlattice is still starting.");
  const response = await roomsRequest(here, path, body).catch(() => {
    throw new Error("The group chats can't be reached now.");
  });
  const contents: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    throw new Error(
      Schema.is(PoolError)(contents) ? contents.message : "The group chats refused this.",
    );
  }
  return contents;
}

/** Once this is done, the app shows it. */
async function act(action: RoomAction) {
  await ask("", action);
  // It worked. If this fails, `follow` still brings it.
  await ask("").then(publish, () => undefined);
}

export const theRoom = {
  saveBot: (bot: Omit<Extract<RoomAction, { do: "save bot" }>, "do">) =>
    act({ do: "save bot", ...bot }),
  removeBot: (id: BotId) => act({ do: "remove bot", id }),
  save: (room: Omit<Extract<RoomAction, { do: "save room" }>, "do">) =>
    act({ do: "save room", ...room }),
  remove: (id: RoomId) => act({ do: "remove room", id }),
  /** With the same ID it is sent once, however often this is tried. */
  say: (room: RoomId, id: RoomMessageId, text: string) => act({ do: "say", room, id, text }),
  callAgain: (message: RoomMessageId) => act({ do: "call again", message }),
  read: (room: RoomId) => act({ do: "read", room }),
};

export const isRoomId = Schema.is(RoomId);
export const newBotId = () => BotId.make(crypto.randomUUID());
export const newRoomId = () => RoomId.make(crypto.randomUUID());
export const newRoomMessageId = () => RoomMessageId.make(crypto.randomUUID());

export const roomPath = (id: RoomId) => `/messages?${new URLSearchParams({ room: id }).toString()}`;

/** The bots in a chat, in its order. */
export const botsOf = (room: Room, bots: readonly RoomBot[]) =>
  room.bots.flatMap((id) => bots.find((bot) => bot.id === id) ?? []);

const RETRY = 5000;
/** The server starts together with the app. */
const STARTING = 1000;
/** Without a connection nothing is sent, so this only looks whether there is one. */
const CONNECTING = 100;
const isConnected = () => {
  const here = readPrimaryEnvironmentId();
  return here !== null && readPreparedConnection(here) !== null;
};
let snapshot: Rooms | null = null;
let started = false;
const listeners = new Set<() => void>();

function publish(reply: unknown) {
  const next = Schema.decodeUnknownSync(Rooms)(reply);
  if (next.version === snapshot?.version) return;
  snapshot = next;
  for (const listener of listeners) listener();
}

/** The server answers when there is something new, so messages show up at once. */
async function follow() {
  // Nobody has to know while no one looks.
  while (listeners.size > 0) {
    try {
      const seen = snapshot === null ? "" : `?seen=${snapshot.version}`;
      publish(await ask(seen));
    } catch {
      const wait = snapshot !== null ? RETRY : isConnected() ? STARTING : CONNECTING;
      await new Promise((resolve) => setTimeout(resolve, wait));
    }
  }
  started = false;
}

export function subscribeRooms(listener: () => void) {
  listeners.add(listener);
  if (!started && isTauri()) {
    started = true;
    void follow();
  }
  return () => void listeners.delete(listener);
}

export const readRooms = () => snapshot;
export const useRooms = () => useSyncExternalStore(subscribeRooms, readRooms);

/** The newest messages of a group chat. `null` until they are here. */
export function useRoomPage(room: RoomId, limit: number) {
  const version = useRooms()?.version;
  const [page, setPage] = useState<RoomPage | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  useEffect(() => {
    let current = true;
    ask(`/messages?${new URLSearchParams({ room, limit: String(limit) }).toString()}`)
      .then((reply) => {
        if (!current) return;
        const next = Schema.decodeUnknownSync(RoomPage)(reply);
        setPage((before) => keepUnchanged(before, next));
        setProblem(null);
      })
      .catch((error: unknown) => current && setProblem(describe(error)));
    return () => {
      current = false;
    };
  }, [room, limit, version]);
  return { page, problem };
}
