import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { DEFAULTS, isShown, MAX_TEXT_LENGTH, parseOptions } from "./options";

const parse = (value: unknown) => parseOptions(JSON.stringify(value));

describe("parseOptions", () => {
  it("shows nothing without stored options or with broken ones", () => {
    for (const stored of [null, "", "{", "null", "7", '"lattice"', "[]"]) {
      expect(parseOptions(stored)).toEqual(DEFAULTS);
    }
    expect(DEFAULTS.show).toBe("none");
  });

  it("keeps good options next to wrong ones", () => {
    const options = parse({
      show: "rain",
      area: "moon",
      strength: "9",
      speed: 500,
      size: 1,
      blur: 3.6,
    });
    expect(options).toEqual({ ...DEFAULTS, show: "rain", speed: 200, size: 9, blur: 4 });
  });

  it("reads back what was written", () => {
    const options = {
      ...DEFAULTS,
      show: "own",
      area: "chat",
      fit: "contain",
      own: { kind: "video", id: "a", name: "a.mp4" },
      ascii: true,
      motion: true,
    };
    expect(parse(options)).toEqual(options);
  });

  it("does not show a picture that it can't name", () => {
    for (const own of [
      null,
      { kind: "image" },
      { kind: "script", id: "a" },
      { kind: "text", text: " \n" },
    ]) {
      const options = parse({ show: "own", own });
      expect(options.show).toBe("none");
      expect(options.own).toBeNull();
    }
    expect(isShown({ ...DEFAULTS, show: "own" })).toBe(false);
  });

  it("limits pasted text", () => {
    const { own } = parse({
      show: "own",
      own: { kind: "text", text: "x".repeat(MAX_TEXT_LENGTH + 1) },
    });
    expect(own).toEqual({ kind: "text", text: "x".repeat(MAX_TEXT_LENGTH) });
  });
});

describe("stored options", () => {
  const values = new Map<string, string>();
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
  };
  const load = () => {
    vi.resetModules();
    return import("./options");
  };

  beforeEach(() => {
    values.clear();
    vi.stubGlobal("window", new EventTarget());
    vi.stubGlobal("localStorage", storage);
  });
  afterEach(() => vi.unstubAllGlobals());

  it("are there after a reload", async () => {
    expect((await load()).setOptions({ show: "waves", strength: 40 })).toBe(true);
    expect((await load()).getOptions()).toEqual({ ...DEFAULTS, show: "waves", strength: 40 });
  });

  it("still apply when the browser refuses to keep them", async () => {
    const refuse = () => {
      throw new DOMException("full", "QuotaExceededError");
    };
    vi.stubGlobal("localStorage", { getItem: refuse, setItem: refuse });
    const { getOptions, setOptions, subscribeOptions } = await load();
    const listener = vi.fn();
    subscribeOptions(listener);
    expect(getOptions()).toEqual(DEFAULTS);
    expect(setOptions({ show: "stars" })).toBe(false);
    expect(getOptions().show).toBe("stars");
    expect(listener).toHaveBeenCalledOnce();
  });

  it("follow a change made in another window", async () => {
    const { getOptions, setOptions, subscribeOptions } = await load();
    const listener = vi.fn();
    const stop = subscribeOptions(listener);
    setOptions({ show: "stars" });
    const [key] = values.keys();
    values.set(key!, JSON.stringify({ show: "rain" }));
    const tell = (from: string) =>
      window.dispatchEvent(Object.assign(new Event("storage"), { key: from }));
    tell("something else");
    expect(getOptions().show).toBe("stars");
    tell(key!);
    expect(getOptions().show).toBe("rain");
    expect(listener).toHaveBeenCalledTimes(2);
    stop();
    tell(key!);
    expect(listener).toHaveBeenCalledTimes(2);
  });
});
