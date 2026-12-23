import type { BotId, Room, RoomMessage } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import { roomArrivals } from "../talk/notify";
import { heads, waitingFor } from "./messages";

const grok = "grok" as BotId;
const claude = "claude" as BotId;

const message = (id: string, minute: number, rest: Partial<RoomMessage> = {}) =>
  ({
    id,
    from: null,
    name: "",
    text: id,
    at: new Date(2026, 11, 22, 12, minute).getTime(),
    calls: [],
    held: false,
    ...rest,
  }) as RoomMessage;

const call = (bot: BotId, state: RoomMessage["calls"][number]["state"]) => ({
  bot,
  state,
  problem: null,
});

it("names the writer again after someone else or a pause", () => {
  const list = [
    message("a", 0),
    message("b", 1),
    message("c", 2, { from: grok }),
    message("d", 3, { from: claude }),
    message("e", 20, { from: claude }),
  ];
  expect(list.filter((entry, index) => heads(list[index - 1], entry)).map(({ id }) => id)).toEqual([
    "a",
    "c",
    "d",
    "e",
  ]);
});

describe("waitingFor", () => {
  const asked = message("a", 0, { calls: [call(grok, "called"), call(claude, "called")] });

  it("names the bots that wrote nothing since", () => {
    expect(waitingFor(asked, [], [grok, claude])).toEqual([grok, claude]);
    expect(waitingFor(asked, [message("b", 1, { from: grok })], [grok, claude])).toEqual([claude]);
  });

  it("does not wait for one that left, was not reached, or was called again", () => {
    expect(waitingFor(asked, [], [claude])).toEqual([claude]);
    expect(waitingFor(message("a", 0, { calls: [call(grok, "failed")] }), [], [grok])).toEqual([]);
    const again = message("b", 1, { calls: [call(grok, "called"), call(claude, "failed")] });
    expect(waitingFor(asked, [again], [grok, claude])).toEqual([claude]);
  });
});

it("tells of what bots write, once, and not of your own messages", () => {
  const room = (id: string, last: RoomMessage | null, unread = 1) =>
    ({ id, name: "Release", bots: [grok], checkIn: null, unread, last }) as unknown as Room;
  const said = (id: string) => message(id, 0, { from: grok, name: "Grok" });
  const rooms = [
    room("new", said("m1")),
    room("known", said("m2")),
    room("read", said("m3"), 0),
    room("own", message("m4", 0), 0),
    room("empty", null, 0),
  ];
  expect(roomArrivals(new Set(["m2"]), rooms)).toEqual([
    { id: "new", title: "Grok in Release", latest: rooms[0]?.last },
  ]);
});
