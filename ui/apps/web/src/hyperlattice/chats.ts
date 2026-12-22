import { daemon, describe } from "./daemon";
import { Chat, type ChatItem, type MachineId, type ThreadId } from "./protocol";

/** Log entries to read. The daemon reads the newest ones. */
const LIMIT = 2000;
const OWN_MS = 800;
/** Also tells the owner that someone is still here, so it stays under the daemon's limit. */
const OTHER_MS = 2000;
const HIDDEN_MS = 6000;

export type Conversation = Omit<Chat, "items"> & { items: readonly ChatItem[] };

/** A message sent from this app that the thread's log doesn't show yet. */
export type Sent = { messageId: string; text: string; at: string };

type Room = {
  conversation: Conversation | null;
  /** Why it cannot be read. */
  problem: string | null;
  sent: readonly Sent[];
  /** The app's ID for messages it sent, by the item that turned out to be them. */
  names: ReadonlyMap<number, string>;
  listeners: Set<() => void>;
  ask: () => void;
};

const rooms = new Map<ThreadId, Room>();

/** Keeps the objects that did not change, so that their rows don't render again. */
function merge(old: readonly ChatItem[], next: ChatItem[]) {
  const known = new Map(old.map((item) => [item.seq, item]));
  return next.map((item) => {
    const before = known.get(item.seq);
    return before && JSON.stringify(before) === JSON.stringify(item) ? before : item;
  });
}

/** What can change while the log stays the same. */
function aside(chat: Omit<Chat, "items"> | null) {
  return chat && [chat.open, chat.viewers, chat.waiting, chat.reach, chat.sending, chat.problem];
}

/** Finds the messages this app sent among the new ones in the log. */
function recognize(room: Room, before: number, items: readonly ChatItem[]) {
  if (room.sent.length === 0) return;
  const names = new Map(room.names);
  const sent = [...room.sent];
  for (const item of items) {
    // Someone else's daemon puts the sender's name above the message.
    if (item.kind !== "user" || item.seq <= before || names.has(item.seq)) continue;
    const index = sent.findIndex(({ text }) => item.text.trim().endsWith(text.trim()));
    const [match] = index === -1 ? [] : sent.splice(index, 1);
    if (match) names.set(item.seq, match.messageId);
  }
  room.names = names;
  room.sent = sent;
}

function open(machine: MachineId, thread: ThreadId): Room {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let known: string | null = null;
  let asking = false;
  const room: Room = {
    conversation: null,
    problem: null,
    sent: [],
    names: new Map(),
    listeners: new Set(),
    ask: () => void ask(),
  };
  const ask = async () => {
    clearTimeout(timer);
    if (asking || room.listeners.size === 0) return;
    asking = true;
    const own = daemon.getSnapshot().status?.machine.id === machine;
    try {
      const { items, ...rest } = await daemon.call(
        { method: "chat", params: { machine, thread, known, limit: LIMIT } },
        Chat,
      );
      const before = room.conversation;
      const changed =
        items !== null || JSON.stringify(aside(before)) !== JSON.stringify(aside(rest));
      if (items) recognize(room, before?.items.at(-1)?.seq ?? -1, items);
      known = rest.version;
      const recovered = room.problem !== null;
      room.problem = null;
      room.conversation = {
        ...rest,
        // The daemon only says these when it reads the log.
        turns: items ? rest.turns : (before?.turns ?? []),
        earlier: items ? rest.earlier : (before?.earlier ?? false),
        items: items ? merge(before?.items ?? [], items) : (before?.items ?? []),
      };
      if (changed || recovered) for (const listener of room.listeners) listener();
    } catch (error) {
      known = null;
      const problem = describe(error);
      const changed = room.problem !== problem;
      room.problem = problem;
      // The owner may have closed the chat. It must not stay on the screen.
      if (!own) room.conversation = null;
      if (changed) for (const listener of room.listeners) listener();
    }
    asking = false;
    if (room.listeners.size > 0) {
      timer = setTimeout(ask, document.hidden ? HIDDEN_MS : own ? OWN_MS : OTHER_MS);
    }
  };
  return room;
}

export function roomOf(thread: ThreadId): Room | undefined {
  return rooms.get(thread);
}

/** Reads a thread's chat, again and again while someone listens. */
export function watchChat(machine: MachineId, thread: ThreadId, listener: () => void) {
  let room = rooms.get(thread);
  if (!room) {
    room = open(machine, thread);
    rooms.set(thread, room);
  }
  const { listeners, ask } = room;
  listeners.add(listener);
  ask();
  return () => {
    listeners.delete(listener);
  };
}

/** Shows a message at once and until the log has it. */
export function remember(thread: ThreadId, message: Sent) {
  const room = rooms.get(thread);
  if (!room) return () => {};
  room.sent = [...room.sent, message];
  for (const listener of room.listeners) listener();
  room.ask();
  return () => {
    room.sent = room.sent.filter(({ messageId }) => messageId !== message.messageId);
    for (const listener of room.listeners) listener();
  };
}
