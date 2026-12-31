import type { ScopedThreadRef } from "@t3tools/contracts";
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  BOTS_KEY,
  botNeedsYou,
  botProgress,
  botThreadKey,
  faceOf,
  isBot,
  listBots,
  parseBotThreadKey,
  pinBot,
  unpinBot,
} from "./bots";

const shells = vi.hoisted(() => new Map<string, { title: string }>());
vi.mock("../../../state/entities", () => ({
  readThreadShell: (ref: ScopedThreadRef) => shells.get(`${ref.environmentId}/${ref.threadId}`) ?? null,
}));
const { botMenu, chooseBot } = await import("./botMenu");

const kept = new Map<string, string>();
vi.stubGlobal("localStorage", {
  getItem: (key: string) => kept.get(key) ?? null,
  setItem: (key: string, value: string) => void kept.set(key, value),
});

beforeEach(() => {
  kept.clear();
  shells.clear();
});

describe("bots store", () => {
  it("pins a long-lived thread with a name and a generated face", () => {
    const key = botThreadKey("here", "billing");
    const bot = pinBot(key, { name: "Billing module refactor" });
    expect(bot).toMatchObject({ threadKey: key, name: "Billing module refactor" });
    expect(bot?.face).toEqual(faceOf(key));
    expect(listBots()).toEqual([bot]);
    expect(JSON.parse(kept.get(BOTS_KEY) ?? "null")).toEqual([bot]);
  });

  it("keeps a bot's spot when it is pinned again, and can take an emoji face", () => {
    pinBot(botThreadKey("here", "a"), { name: "First" });
    pinBot(botThreadKey("here", "b"), { name: "Second" });
    pinBot(botThreadKey("here", "a"), { name: "Billing module refactor", face: { emoji: "🤖" } });
    expect(listBots().map(({ threadKey, name, face }) => ({ threadKey, name, face }))).toEqual([
      {
        threadKey: "here/a",
        name: "Billing module refactor",
        face: { emoji: "🤖" },
      },
      { threadKey: "here/b", name: "Second", face: faceOf("here/b") },
    ]);
  });

  it("unpins a bot and treats sidebar keys as the same thread", () => {
    pinBot("here:draft", { name: "Draft API documentation" });
    expect(isBot("here/draft")).toBe(true);
    expect(unpinBot("here/draft")).toBe(true);
    expect(listBots()).toEqual([]);
    expect(unpinBot("here/draft")).toBe(false);
  });

  it("starts empty when the store is broken, and drops unreadable rows", () => {
    for (const bad of ["{", "null", "7", '"bots"']) {
      kept.set(BOTS_KEY, bad);
      expect(listBots()).toEqual([]);
    }
    kept.set(
      BOTS_KEY,
      JSON.stringify([
        { threadKey: "here/ok", name: "Ok", face: { hue: 200, shape: "hex" } },
        { threadKey: "", name: "Nope" },
        { threadKey: "broken", name: "Unroutable" },
        { name: "Missing key" },
        { threadKey: "here/ok", name: "Duplicate" },
        { threadKey: "here/face", name: "Face", face: "👾" },
      ]),
    );
    expect(listBots()).toEqual([
      { threadKey: "here/ok", name: "Ok", face: { hue: 200, shape: "hex" } },
      { threadKey: "here/face", name: "Face", face: { emoji: "👾" } },
    ]);
  });

  it("keeps bot changes in memory if storage is full", () => {
    const fail = vi.spyOn(localStorage, "setItem").mockImplementation(() => {
      throw new Error("full");
    });
    try {
      expect(pinBot("broken")).toBeNull();
      pinBot("here/ok");
      expect(isBot("here/ok")).toBe(true);
      expect(unpinBot("here/ok")).toBe(true);
      expect(listBots()).toEqual([]);
    } finally {
      fail.mockRestore();
    }
  });

  it("gives the same generated face to the same thread", () => {
    expect(faceOf("here/billing")).toEqual(faceOf("here:billing"));
    expect(faceOf("here/billing")).not.toEqual(faceOf("here/draft"));
  });
});

describe("bot keys", () => {
  it("reads idea keys and sidebar keys", () => {
    expect(parseBotThreadKey("here/t1")).toEqual({ environmentId: "here", threadId: "t1" });
    expect(parseBotThreadKey("here:t1")).toEqual({ environmentId: "here", threadId: "t1" });
    expect(parseBotThreadKey("broken")).toBeNull();
  });
});

describe("botNeedsYou", () => {
  it("marks a bot when the thread needs input or approval", () => {
    expect(botNeedsYou(null)).toBe(false);
    expect(botNeedsYou({ hasPendingApprovals: false, hasPendingUserInput: false })).toBe(false);
    expect(botNeedsYou({ hasPendingApprovals: true, hasPendingUserInput: false })).toBe(true);
    expect(botNeedsYou({ hasPendingApprovals: false, hasPendingUserInput: true })).toBe(true);
    expect(
      botNeedsYou({
        hasPendingApprovals: false,
        hasPendingUserInput: false,
        pendingSubagentRequest: "approval",
      }),
    ).toBe(true);
  });
});

describe("botProgress", () => {
  it("keeps a whole percent from the parent, or none", () => {
    expect(botProgress(undefined)).toBeNull();
    expect(botProgress(53.4)).toBe(53);
    expect(botProgress(-4)).toBe(0);
    expect(botProgress(140)).toBe(100);
  });
});

describe("botMenu", () => {
  const ref = { environmentId: "here", threadId: "billing" } as ScopedThreadRef;

  it("offers Make bot, then Remove bot, and pins the thread title", () => {
    expect(botMenu(ref)).toEqual([]);
    shells.set("here/billing", { title: "Billing module refactor" });
    expect(botMenu(ref)).toEqual([
      { id: "hyperlattice-make-bot", label: "Make bot", separatorBefore: true },
    ]);
    expect(chooseBot("hyperlattice-make-bot", ref)).toBe(true);
    expect(listBots()).toMatchObject([{ threadKey: "here/billing", name: "Billing module refactor" }]);
    expect(botMenu(ref)).toEqual([
      { id: "hyperlattice-remove-bot", label: "Remove bot", separatorBefore: true },
    ]);
    expect(chooseBot("hyperlattice-remove-bot", ref)).toBe(true);
    expect(listBots()).toEqual([]);
    expect(chooseBot("other", ref)).toBe(false);
  });
});
