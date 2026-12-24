import type { BotId, Room, RoomMessage } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import { roomArrivals } from "../talk/notify";
import { heads, roomEntries } from "./messages";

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

describe("roomEntries", () => {
  const asked = message("a", 0, { calls: [call(grok, "called"), call(claude, "called")] });
  const bots = [grok, claude];

  it("names the bots that wrote nothing since", () => {
    expect(roomEntries([asked], bots)[0]?.waiting).toEqual([grok, claude]);
    const reply = message("b", 1, { from: grok });
    expect(roomEntries([asked, reply], bots)[0]?.waiting).toEqual([claude]);
  });

  it("does not wait for one that left, was not reached, or was called again", () => {
    expect(roomEntries([asked], [claude])[0]?.waiting).toEqual([claude]);
    const again = message("b", 1, { calls: [call(grok, "called"), call(claude, "failed")] });
    expect(roomEntries([asked, again], bots).map(({ waiting }) => waiting)).toEqual([
      [claude],
      [grok],
    ]);
    const calling = message("c", 2, { calls: [call(grok, "calling")] });
    expect(roomEntries([asked, again, calling], bots).map(({ waiting }) => waiting)).toEqual([
      [claude],
      [],
      [],
    ]);
  });

  it("shows the relay limit only until the owner writes again", () => {
    const list = [
      message("a", 0, { from: claude, held: true }),
      message("b", 1),
      message("c", 2, { from: grok, held: true }),
      message("d", 3, { from: claude }),
    ];
    expect(roomEntries(list, bots).map(({ message, held }) => [message.id, held])).toEqual([
      ["a", false],
      ["b", false],
      ["c", true],
      ["d", false],
    ]);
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
