/**
 * Who is looking at what, as it happens. It has its own socket, so that a busy chat never holds up
 * a cursor. Everyone in a thread connects to the server of the device that owns the thread.
 */
import * as Schema from "effect/Schema";

import { ThreadId } from "../baseSchemas.ts";

export const LIVE_PATH = "/api/hyperlattice/live";
/** The most bytes in one message from a client. */
export const LIVE_MAX_BYTES = 16 * 1024;
/** The most messages a client may send in one second. Clients send at most one move per frame. */
export const LIVE_MAX_RATE = 240;
export const LIVE_MAX_DRAFT = 2000;
export const LIVE_MAX_NOTE = 140;

const Fraction = Schema.Finite.check(Schema.isBetween({ minimum: -1, maximum: 2 }));
const Count = Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 10_000_000 }));

/**
 * A place that means the same on every screen, whatever its size: a part of the interface that
 * everyone has, and where in it.
 */
export const LivePoint = Schema.Struct({
  /** Such as `row:<timeline row>`, `message:<message>` or `composer`. */
  anchor: Schema.String.check(Schema.isMaxLength(300)),
  /** Fractions of the anchor's size, for when `text` finds nothing. */
  x: Fraction,
  y: Fraction,
  /** The character under the pointer. Only right for a reader whose anchor has `length` too. */
  text: Schema.optionalKey(Schema.Struct({ offset: Count, length: Count })),
});
export type LivePoint = typeof LivePoint.Type;

export const LiveTyping = Schema.Struct({
  /** Only sent if its writer chose to show what they write in this thread. */
  draft: Schema.optionalKey(
    Schema.Struct({ text: Schema.String.check(Schema.isMaxLength(LIVE_MAX_DRAFT)), caret: Count }),
  ),
});
export type LiveTyping = typeof LiveTyping.Type;

export const LivePeerId = Schema.String.pipe(Schema.brand("LivePeerId"));
export type LivePeerId = typeof LivePeerId.Type;

const coordinate = (maximum: number) => Schema.Int.check(Schema.isBetween({ minimum: 0, maximum }));
const BoardPoint = Schema.Struct({ x: coordinate(1000), y: coordinate(625) });
export type BoardPoint = typeof BoardPoint.Type;
const ink = Schema.Literals(["Slate", "Blue", "Rose", "Green", "Orange"]);
const BoardStroke = Schema.Struct({
  author: LivePeerId,
  ink,
  points: Schema.Array(BoardPoint),
});
export type BoardStroke = typeof BoardStroke.Type;
const BoardEdit = Schema.Union([
  Schema.Struct({ tool: Schema.Literal("start"), ink, at: BoardPoint }),
  Schema.Struct({ tool: Schema.Literal("draw"), at: BoardPoint }),
  Schema.Struct({ tool: Schema.Literal("pointer"), at: Schema.NullOr(BoardPoint) }),
  Schema.Struct({ tool: Schema.Literal("undo") }),
  Schema.Struct({ tool: Schema.Literal("clear") }),
]);
export type BoardEdit = typeof BoardEdit.Type;

/** Apply in server order. Limit even a single uninterrupted pen drag and keep snapshots bounded. */
export function editBoard(
  strokes: readonly BoardStroke[],
  author: LivePeerId,
  edit: BoardEdit,
): readonly BoardStroke[] {
  switch (edit.tool) {
    case "pointer":
      return strokes;
    case "clear":
      return [];
    case "undo": {
      const last = strokes.findLastIndex((stroke) => stroke.author === author);
      return last < 0 ? strokes : strokes.filter((_, index) => index !== last);
    }
    case "start":
      return [...strokes.slice(-255), { author, ink: edit.ink, points: [edit.at] }];
    case "draw": {
      const last = strokes.findLastIndex((stroke) => stroke.author === author);
      const stroke = strokes[last];
      if (!stroke) return strokes;
      // Pointer-up often repeats the last sample. Preserve a single tap as a dot.
      const previous = stroke.points.at(-1);
      if (previous?.x === edit.at.x && previous.y === edit.at.y) return strokes;
      const next = [...strokes];
      next[last] = { ...stroke, points: [...stroke.points, edit.at].slice(-8192) };
      let remaining = 8192;
      for (let index = next.length - 1; index >= 0; index--) {
        remaining -= next[index]!.points.length;
        if (remaining < 0) return next.slice(index + 1);
      }
      return next;
    }
  }
}

export const LiveClientMessage = Schema.Union([
  /**
   * Must come first, and again when it changes. The server uses the name only for the owner's own
   * devices; it knows what linked people are called.
   */
  Schema.Struct({
    type: Schema.Literal("hello"),
    name: Schema.String.check(Schema.isMaxLength(200)),
    /** Whether others may see this one. Someone hidden still sees others. */
    visible: Schema.Boolean,
  }),
  /** Which thread is on screen. Forgets the pointer and the typing in the last one. */
  Schema.Struct({ type: Schema.Literal("open"), thread: Schema.NullOr(ThreadId) }),
  Schema.Struct({ type: Schema.Literal("boardSync") }),
  Schema.Struct({ type: Schema.Literal("board"), edit: BoardEdit }),
  Schema.Struct({ type: Schema.Literal("move"), at: Schema.NullOr(LivePoint) }),
  Schema.Struct({ type: Schema.Literal("press"), at: LivePoint }),
  /** The place at the top of the chat, for those who follow. */
  Schema.Struct({ type: Schema.Literal("scroll"), at: LivePoint }),
  Schema.Struct({ type: Schema.Literal("typing"), typing: Schema.NullOr(LiveTyping) }),
  /** Asks everyone who may see the thread to look at a place in it. */
  Schema.Struct({
    type: Schema.Literal("point"),
    at: LivePoint,
    note: Schema.String.check(Schema.isMaxLength(LIVE_MAX_NOTE)),
  }),
]);
export type LiveClientMessage = typeof LiveClientMessage.Type;

/** One window of one person. */
export const LivePeer = Schema.Struct({
  id: LivePeerId,
  name: Schema.String,
  /** Whether this is one of the owner's own devices. */
  owner: Schema.Boolean,
  thread: Schema.NullOr(ThreadId),
  /** These three only for a reader in the same thread. */
  at: Schema.NullOr(LivePoint),
  scroll: Schema.NullOr(LivePoint),
  typing: Schema.NullOr(LiveTyping),
});
export type LivePeer = typeof LivePeer.Type;

export const LiveServerMessage = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("boardSync"),
    thread: ThreadId,
    self: LivePeerId,
    strokes: Schema.Array(BoardStroke),
  }),
  Schema.Struct({
    type: Schema.Literal("board"),
    thread: ThreadId,
    author: LivePeerId,
    edit: BoardEdit,
  }),
  /** The answer to the first `hello`, and to each `open`: everyone else this client may see. */
  Schema.Struct({
    type: Schema.Literal("here"),
    peers: Schema.Array(LivePeer),
    /** Only after an authorized open, on servers that understand board messages. */
    boardThread: Schema.optionalKey(ThreadId),
  }),
  /** Someone came, went to another thread or changed their name. */
  Schema.Struct({ type: Schema.Literal("peer"), peer: LivePeer }),
  Schema.Struct({ type: Schema.Literal("left"), id: LivePeerId }),
  Schema.Struct({ type: Schema.Literal("move"), id: LivePeerId, at: Schema.NullOr(LivePoint) }),
  Schema.Struct({ type: Schema.Literal("press"), id: LivePeerId, at: LivePoint }),
  Schema.Struct({ type: Schema.Literal("scroll"), id: LivePeerId, at: LivePoint }),
  Schema.Struct({
    type: Schema.Literal("typing"),
    id: LivePeerId,
    typing: Schema.NullOr(LiveTyping),
  }),
  Schema.Struct({
    type: Schema.Literal("point"),
    id: LivePeerId,
    name: Schema.String,
    thread: ThreadId,
    at: LivePoint,
    note: Schema.String,
  }),
]);
export type LiveServerMessage = typeof LiveServerMessage.Type;
