import { expect, it } from "vite-plus/test";

import { type ProjectShare, type ShareableThread, seesThread } from "./sharing.ts";

const since = "2026-12-20T12:00:00.000Z";
const at = Date.parse(since);
const share = (rest: Partial<ProjectShare> = {}) => ({
  app: { since, past: false, show: [], hide: [], ...rest },
});
const thread = (id: string, rest: Partial<ShareableThread> = {}): ShareableThread => ({
  id,
  project: "app",
  created: at + 1,
  parent: null,
  ...rest,
});
const old = { created: at - 1 };
const parent = thread("parent");
const child = thread("child", { parent: "parent" });
const grandchild = thread("grandchild", { parent: "child" });
const others = [parent, child, grandchild];

it.each<[string, ReturnType<typeof share>, ShareableThread, boolean]>([
  ["a new thread", share(), thread("a"), true],
  ["one from the moment of sharing", share(), thread("a", { created: at }), true],
  ["an old thread", share(), thread("a", old), false],
  ["an old thread with all shared", share({ past: true }), thread("a", old), true],
  ["an old thread that is shown", share({ show: ["a"] }), thread("a", old), true],
  ["a hidden thread", share({ hide: ["a"] }), thread("a"), false],
  ["a hidden thread with all shared", share({ past: true, hide: ["a"] }), thread("a"), false],
  ["one both shown and hidden", share({ show: ["a"], hide: ["a"] }), thread("a"), false],
  ["a thread of another project", share({ past: true }), thread("a", { project: "b" }), false],
  ["one of a project named like a property", share(), thread("a", { project: "toString" }), false],
  ["the child of a seen thread", share(), child, true],
  ["the child of a hidden thread", share({ hide: ["parent"] }), child, false],
  ["its grandchild", share({ past: true, hide: ["parent"] }), grandchild, false],
  ["a child shown by itself", share({ hide: ["parent"], show: ["child"] }), child, true],
  ["a new child of a deleted thread", share(), thread("a", { parent: "gone" }), false],
  [
    "a child of a deleted thread with all shared",
    share({ past: true }),
    thread("a", { parent: "gone" }),
    true,
  ],
])("%s", (_name, shares, asked, seen) => {
  expect(seesThread(shares, asked, (id) => others.find((other) => other.id === id))).toBe(seen);
});

it("a new thread that came out of an old one stays hidden", () => {
  const before = thread("parent", old);
  expect(seesThread(share(), child, () => before)).toBe(false);
});

it("threads that name each other end the search", () => {
  const loop = thread("a", { parent: "b" });
  expect(seesThread(share(), loop, () => ({ ...loop, id: "b", parent: "a" }))).toBe(false);
});
