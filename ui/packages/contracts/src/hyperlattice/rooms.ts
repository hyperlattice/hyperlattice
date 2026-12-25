/**
 * Group chats with the owner's AIs. Each is an agent that they are signed in to on this computer,
 * and so runs on their subscription, or one that is called with an API key, or a bot with a
 * webhook, such as Grok Bot. A bot sends its answer to an address that comes with the call.
 */
import * as Schema from "effect/Schema";

/** For the owner's app. */
export const ROOMS_PATH = "/api/hyperlattice/rooms";
/** Where a bot sends what it says, followed by its token. All that others can reach. */
export const BOT_PATH = "/api/hyperlattice/bot";

export const roomProviders = {
  chatgpt: {
    name: "ChatGPT",
    endpoint: "https://api.openai.com/v1/chat/completions",
    model: "gpt-4.1-mini",
  },
  gemini: {
    name: "Gemini",
    endpoint: "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
    model: "gemini-2.5-flash",
  },
} as const;

export function roomProvider(url: string) {
  const match = /^ai:\/\/(chatgpt|gemini)\/([a-zA-Z0-9._-]{1,120})$/.exec(url);
  if (!match) return null;
  const id = match[1] as keyof typeof roomProviders;
  return { id, ...roomProviders[id], model: match[2]! };
}

/**
 * The agents that can take part with their own sign-in. Others may use tools while they write, and
 * a chat also holds what bots from the internet say.
 */
export const roomAgentDrivers: readonly string[] = [
  "claudeAgent",
  "codex",
  "cursor",
  "antigravity",
];

export type RoomAgent = { readonly instanceId: string; readonly model: string };

export const roomAgentUrl = ({ instanceId, model }: RoomAgent) =>
  `agent://${instanceId}/${encodeURIComponent(model)}`;

export function roomAgent(url: string): RoomAgent | null {
  const match = /^agent:\/\/([a-zA-Z][a-zA-Z0-9_-]{0,63})\/([^/\s]{1,400})$/.exec(url);
  if (!match) return null;
  try {
    return { instanceId: match[1]!, model: decodeURIComponent(match[2]!) };
  } catch {
    return null;
  }
}

export const ROOM_MAX_CHARACTERS = 8000;
export const ROOM_MAX_BOTS = 10;
/** How many answers in a row bots pass to each other before someone has to write. */
export const ROOM_MAX_RELAYS = 6;
export const ROOM_CHECK_INS = [1, 4, 12, 24] as const;

const uuid = Schema.String.check(Schema.isPattern(/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/));
export const BotId = uuid.pipe(Schema.brand("BotId"));
export type BotId = typeof BotId.Type;
export const RoomId = uuid.pipe(Schema.brand("RoomId"));
export type RoomId = typeof RoomId.Type;
export const RoomMessageId = uuid.pipe(Schema.brand("RoomMessageId"));
export type RoomMessageId = typeof RoomMessageId.Type;

/** One line, and no `@`, which starts a mention. */
const Name = Schema.String.check(Schema.isPattern(/^(?=.*\S)[^@\p{Cc}]{1,40}$/u));

export const RoomBot = Schema.Struct({
  id: BotId,
  name: Schema.String,
  url: Schema.String,
  /** The key itself is never sent back. */
  hasKey: Schema.Boolean,
  /** Why the last call to it failed. */
  problem: Schema.NullOr(Schema.String),
});
export type RoomBot = typeof RoomBot.Type;

export const RoomMessage = Schema.Struct({
  id: RoomMessageId,
  /** `null` for the owner. */
  from: Schema.NullOr(BotId),
  /** The bot's name when it wrote this. Empty for the owner. */
  name: Schema.String,
  /** Markdown. */
  text: Schema.String,
  /** Milliseconds. */
  at: Schema.Number,
  calls: Schema.Array(
    Schema.Struct({
      bot: BotId,
      state: Schema.Literals(["calling", "called", "failed"]),
      problem: Schema.NullOr(Schema.String),
    }),
  ),
  /** It mentions a bot that was not called, because bots had answered each other too often. */
  held: Schema.Boolean,
});
export type RoomMessage = typeof RoomMessage.Type;

export const Room = Schema.Struct({
  id: RoomId,
  name: Schema.String,
  bots: Schema.Array(BotId),
  /** Every so many hours, its bots are asked whether they have something to say. */
  checkIn: Schema.NullOr(Schema.Number),
  unread: Schema.Int,
  last: Schema.NullOr(RoomMessage),
});
export type Room = typeof Room.Type;

/** `GET /?seen=`: replies once there is a newer version than that, or after a while. */
export const Rooms = Schema.Struct({
  version: Schema.Number,
  bots: Schema.Array(RoomBot),
  /** Latest first. */
  rooms: Schema.Array(Room),
});
export type Rooms = typeof Rooms.Type;

/** `GET /messages?room=&limit=`: the newest ones, oldest first. */
export const RoomPage = Schema.Struct({
  messages: Schema.Array(RoomMessage),
  more: Schema.Boolean,
});
export type RoomPage = typeof RoomPage.Type;

/** `POST /`. IDs come from the app, so that trying again changes nothing. */
export const RoomAction = Schema.Union([
  Schema.Struct({
    do: Schema.Literal("save bot"),
    id: BotId,
    name: Name,
    url: Schema.String.check(Schema.isMaxLength(2000)),
    /** `null` keeps the one it has. */
    key: Schema.NullOr(Schema.String.check(Schema.isMaxLength(4000))),
  }),
  Schema.Struct({ do: Schema.Literal("remove bot"), id: BotId }),
  Schema.Struct({
    do: Schema.Literal("save room"),
    id: RoomId,
    name: Name,
    bots: Schema.Array(BotId).check(Schema.isMaxLength(ROOM_MAX_BOTS)),
    checkIn: Schema.NullOr(Schema.Literals(ROOM_CHECK_INS)),
  }),
  Schema.Struct({ do: Schema.Literal("remove room"), id: RoomId }),
  Schema.Struct({
    do: Schema.Literal("say"),
    room: RoomId,
    id: RoomMessageId,
    text: Schema.String,
  }),
  Schema.Struct({ do: Schema.Literal("call again"), message: RoomMessageId }),
  Schema.Struct({ do: Schema.Literal("read"), room: RoomId }),
]);
export type RoomAction = typeof RoomAction.Type;

const mentions = (text: string, name: string) => {
  const plain = name.trim().replace(/[\\^$.*+?()[\]{}|]/g, "\\$&");
  return new RegExp(`(?<![\\p{L}\\p{N}_@])@${plain}(?![\\p{L}\\p{N}_])`, "iu").test(text);
};

/**
 * The bots that a message is for: those it mentions. The owner can also write `@everyone`, and
 * needs no mention for a single webhook or agent. Only the owner can call an agent or a provider.
 */
export function calledBots<
  Bot extends { readonly id: string; readonly name: string; readonly url?: string },
>(text: string, bots: readonly Bot[], from: string | null): Bot[] {
  const others = bots.filter(
    ({ id, url = "" }) => id !== from && (from === null || (!roomProvider(url) && !roomAgent(url))),
  );
  const direct = bots.some((bot) => roomProvider(bot.url ?? ""));
  if (from === null && ((others.length === 1 && !direct) || mentions(text, "everyone")))
    return others;
  // "@Grok Work" is not for "Grok".
  let rest = text;
  const called = new Set<string>();
  for (const { id, name } of bots.toSorted((a, b) => b.name.length - a.name.length)) {
    if (!mentions(rest, name)) continue;
    if (id !== from) called.add(id);
    rest = rest.replaceAll(
      new RegExp(`@${name.trim().replace(/[\\^$.*+?()[\]{}|]/g, "\\$&")}`, "giu"),
      " ",
    );
  }
  return others.filter(({ id }) => called.has(id));
}
