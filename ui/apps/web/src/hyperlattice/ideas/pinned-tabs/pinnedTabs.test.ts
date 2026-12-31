import { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { afterEach, beforeEach, expect, it, vi } from "vite-plus/test";

import { pinTabMenuItem, pinTabMenuItemFor, PIN_TAB_MENU_ID } from "./pinMenu";
import {
  allPinned,
  isPinned,
  listPinned,
  pin,
  PINNED_TABS_STORAGE_KEY,
  togglePin,
  unpin,
} from "./pinnedTabs";
import {
  resetPinnedTabRestoreForTests,
  restorePinnedTabs,
  threadRefFromPinnedTab,
} from "./restorePinnedTabs";

const kept = new Map<string, string>();

beforeEach(() => {
  kept.clear();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => kept.get(key) ?? null,
    setItem: (key: string, value: string) => void kept.set(key, value),
  });
  resetPinnedTabRestoreForTests();
});

afterEach(() => {
  vi.unstubAllGlobals();
  resetPinnedTabRestoreForTests();
});

const THREAD = "env-a:thread-1";
const OTHER = "env-a:thread-2";
const URL_A = "https://example.com/docs";
const URL_B = "https://example.com/release";

it("pins by thread and url, then lists only that thread", () => {
  pin(THREAD, URL_A, "Docs");
  pin(OTHER, URL_B, "Release");
  expect(listPinned(THREAD)).toEqual([
    { threadKey: THREAD, url: URL_A, title: "Docs", environmentId: "env-a", threadId: "thread-1" },
  ]);
  expect(allPinned()).toHaveLength(2);
  expect(isPinned(THREAD, URL_A)).toBe(true);
  expect(isPinned(THREAD, URL_B)).toBe(false);
  const stored = JSON.parse(kept.get(PINNED_TABS_STORAGE_KEY)!) as {
    tabs: Array<{ threadKey: string; url: string }>;
  };
  expect(stored.tabs[0]).toMatchObject({ threadKey: THREAD, url: URL_A });
});

it("updates the title when the same tab is pinned again", () => {
  pin(THREAD, URL_A, "Docs");
  pin(THREAD, URL_A, "Docs v2");
  expect(listPinned(THREAD)).toEqual([
    {
      threadKey: THREAD,
      url: URL_A,
      title: "Docs v2",
      environmentId: "env-a",
      threadId: "thread-1",
    },
  ]);
});

it("unpins and ignores a missing pin", () => {
  pin(THREAD, URL_A);
  unpin(THREAD, URL_A);
  unpin(THREAD, URL_A);
  expect(listPinned(THREAD)).toEqual([]);
  expect(isPinned(THREAD, URL_A)).toBe(false);
});

it("toggles pin state", () => {
  expect(togglePin(THREAD, URL_A, "Docs")).toBe(true);
  expect(isPinned(THREAD, URL_A)).toBe(true);
  expect(togglePin(THREAD, URL_A)).toBe(false);
  expect(isPinned(THREAD, URL_A)).toBe(false);
});

it("treats equivalent urls as the same pin", () => {
  pin(THREAD, "https://example.com");
  expect(isPinned(THREAD, "https://example.com/")).toBe(true);
  unpin(THREAD, "https://example.com/");
  expect(isPinned(THREAD, "https://example.com")).toBe(false);
});

it("ignores a broken store", () => {
  kept.set(PINNED_TABS_STORAGE_KEY, "{broken");
  expect(allPinned()).toEqual([]);
  pin(THREAD, URL_A);
  expect(isPinned(THREAD, URL_A)).toBe(true);
});

it("skips empty urls", () => {
  expect(pin(THREAD, "   ")).toBeNull();
  expect(allPinned()).toEqual([]);
});

it("returns Pin or Unpin for the tab context menu", () => {
  expect(pinTabMenuItem(false)).toEqual({
    id: PIN_TAB_MENU_ID,
    label: "Pin (reopens after a restart)",
  });
  expect(pinTabMenuItem(true)).toEqual({ id: PIN_TAB_MENU_ID, label: "Unpin" });
  pin(THREAD, URL_A);
  expect(pinTabMenuItemFor(THREAD, URL_A).label).toBe("Unpin");
});

it("rebuilds a thread ref from a stored pin", () => {
  const tab = pin(THREAD, URL_A)!;
  expect(threadRefFromPinnedTab(tab)).toEqual({
    environmentId: EnvironmentId.make("env-a"),
    threadId: ThreadId.make("thread-1"),
  });
});

it("restores pinned tabs that are not already open", async () => {
  pin(THREAD, URL_A, "Docs");
  pin(THREAD, URL_B, "Release");
  const opened: string[] = [];
  const threadRef = {
    environmentId: EnvironmentId.make("env-a"),
    threadId: ThreadId.make("thread-1"),
  };
  const result = await restorePinnedTabs(
    async (_ref, url) => {
      opened.push(url);
    },
    {
      threadRef,
      isOpen: (_key, url) => url === URL_A,
    },
  );
  expect(opened).toEqual([URL_B]);
  expect(result.restored.map((tab) => tab.url)).toEqual([URL_B]);
  expect(result.skipped.map((tab) => tab.url)).toEqual([URL_A]);
});

it("is idempotent when restore runs twice", async () => {
  pin(THREAD, URL_A);
  const opened: string[] = [];
  const open = new Set<string>();
  const threadRef = {
    environmentId: EnvironmentId.make("env-a"),
    threadId: ThreadId.make("thread-1"),
  };
  const openPreview = async (_ref: typeof threadRef, url: string) => {
    opened.push(url);
    open.add(url);
  };
  const isOpen = (_key: string, url: string) => open.has(url);
  await restorePinnedTabs(openPreview, { threadRef, isOpen });
  await restorePinnedTabs(openPreview, { threadRef, isOpen });
  expect(opened).toEqual([URL_A]);
});

it("does not open the same pin twice while the first restore is in flight", async () => {
  pin(THREAD, URL_A);
  let release: (() => void) | undefined;
  const started = new Promise<void>((resolve) => {
    release = resolve;
  });
  let finish: (() => void) | undefined;
  const blocked = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const opened: string[] = [];
  const threadRef = {
    environmentId: EnvironmentId.make("env-a"),
    threadId: ThreadId.make("thread-1"),
  };
  const first = restorePinnedTabs(
    async (_ref, url) => {
      opened.push(url);
      release?.();
      await blocked;
    },
    { threadRef, isOpen: () => false },
  );
  await started;
  const second = restorePinnedTabs(
    async (_ref, url) => {
      opened.push(url);
    },
    { threadRef, isOpen: () => false },
  );
  finish?.();
  await Promise.all([first, second]);
  expect(opened).toEqual([URL_A]);
});
