import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { THREAD_ICON_IDS, THREAD_ICON_PALETTE, THREAD_ICONS_STORAGE_KEY } from "./threadIcons";

describe("thread icon palette", () => {
  it("has at least 12 distinct lucide shapes, including the mock workstation and spring plant", () => {
    expect(THREAD_ICON_PALETTE.length).toBeGreaterThanOrEqual(12);
    expect(new Set(THREAD_ICON_IDS).size).toBe(THREAD_ICON_IDS.length);
    expect(THREAD_ICON_IDS).toContain("monitor");
    expect(THREAD_ICON_IDS).toContain("sprout");
  });
});

describe("thread icons", () => {
  const values = new Map<string, string>();
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
  };
  const load = () => {
    vi.resetModules();
    return import("./threadIcons");
  };

  beforeEach(() => {
    values.clear();
    vi.stubGlobal("window", new EventTarget());
    vi.stubGlobal("localStorage", storage);
  });
  afterEach(() => vi.unstubAllGlobals());

  it("starts empty and ignores a missing thread", async () => {
    const icons = await load();
    expect(icons.getThreadIcon("here/t1")).toBeNull();
    expect(icons.get("here/t1")).toBeNull();
  });

  it("sets, reads, and clears an icon for a thread key", async () => {
    const icons = await load();
    const key = icons.keyForThread("here", "t1");
    expect(key).toBe("here/t1");
    icons.setThreadIcon(key, "monitor");
    expect(icons.getThreadIcon(key)).toBe("monitor");
    icons.set(key, "sprout");
    expect(icons.get(key)).toBe("sprout");
    icons.clearThreadIcon(key);
    expect(icons.getThreadIcon(key)).toBeNull();
    icons.setThreadIcon(key, "rocket");
    icons.clear(key);
    expect(icons.get(key)).toBeNull();
  });

  it("keeps icons for different threads apart", async () => {
    const icons = await load();
    icons.setThreadIcon("here/a", "monitor");
    icons.setThreadIcon("here/b", "sprout");
    expect(icons.getThreadIcon("here/a")).toBe("monitor");
    expect(icons.getThreadIcon("here/b")).toBe("sprout");
    icons.clearThreadIcon("here/a");
    expect(icons.getThreadIcon("here/a")).toBeNull();
    expect(icons.getThreadIcon("here/b")).toBe("sprout");
  });

  it("ignores unknown icon ids and empty keys", async () => {
    const icons = await load();
    icons.setThreadIcon("here/t1", "not-an-icon");
    icons.setThreadIcon("", "monitor");
    expect(icons.getThreadIcon("here/t1")).toBeNull();
    expect(icons.readThreadIcons()).toEqual({});
  });

  it("persists under hyperlattice:thread-icons:v1", async () => {
    const icons = await load();
    icons.setThreadIcon("here/t1", "monitor");
    expect(THREAD_ICONS_STORAGE_KEY).toBe("hyperlattice:thread-icons:v1");
    expect(JSON.parse(values.get("hyperlattice:thread-icons:v1")!)).toEqual({
      "here/t1": "monitor",
    });
    const again = await load();
    expect(again.getThreadIcon("here/t1")).toBe("monitor");
  });

  it("drops broken stored values and unknown ids", async () => {
    values.set("hyperlattice:thread-icons:v1", "{");
    expect((await load()).readThreadIcons()).toEqual({});
    values.set(
      "hyperlattice:thread-icons:v1",
      JSON.stringify({ "here/t1": "monitor", "here/t2": "nope", "": "star", extra: 3 }),
    );
    expect((await load()).readThreadIcons()).toEqual({ "here/t1": "monitor" });
  });

  it("still applies when the browser refuses to keep them", async () => {
    const refuse = () => {
      throw new DOMException("full", "QuotaExceededError");
    };
    vi.stubGlobal("localStorage", { getItem: refuse, setItem: refuse });
    const icons = await load();
    const listener = vi.fn();
    icons.subscribeThreadIcons(listener);
    icons.setThreadIcon("here/t1", "sprout");
    expect(icons.getThreadIcon("here/t1")).toBe("sprout");
    expect(listener).toHaveBeenCalledOnce();
  });

  it("keeps cached icons current between subscriptions", async () => {
    const icons = await load();
    const listener = vi.fn();
    const stop = icons.subscribeThreadIcons(listener);
    stop();
    values.set(THREAD_ICONS_STORAGE_KEY, JSON.stringify({ "here/t1": "star" }));
    window.dispatchEvent(Object.assign(new Event("storage"), { key: THREAD_ICONS_STORAGE_KEY }));
    expect(icons.getThreadIcon("here/t1")).toBe("star");
    expect(listener).not.toHaveBeenCalled();
  });

  it("follows a change made in another window", async () => {
    const icons = await load();
    const listener = vi.fn();
    const stop = icons.subscribeThreadIcons(listener);
    icons.setThreadIcon("here/t1", "monitor");
    values.set("hyperlattice:thread-icons:v1", JSON.stringify({ "here/t1": "sprout" }));
    const tell = (from: string) =>
      window.dispatchEvent(Object.assign(new Event("storage"), { key: from }));
    tell("something else");
    expect(icons.getThreadIcon("here/t1")).toBe("monitor");
    tell("hyperlattice:thread-icons:v1");
    expect(icons.getThreadIcon("here/t1")).toBe("sprout");
    expect(listener).toHaveBeenCalled();
    stop();
  });
});
