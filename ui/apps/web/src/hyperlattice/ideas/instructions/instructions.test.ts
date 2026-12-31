import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  applyToFirstMessage,
  readInstructions,
  STORAGE_KEY,
  writeInstructions,
} from "./instructions";

const PROJECT = "env-1/proj-a";
const OTHER = "env-1/proj-b";
const RULES = "Talk to me in French in the chat but always write code comments in English.";

describe("project instructions", () => {
  const values = new Map<string, string>();
  const writes: string[] = [];
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => {
      writes.push(key);
      values.set(key, value);
    },
    removeItem: (key: string) => {
      writes.push(key);
      values.delete(key);
    },
  };

  beforeEach(() => {
    values.clear();
    writes.length = 0;
    vi.stubGlobal("localStorage", storage);
    vi.stubGlobal("sessionStorage", {
      getItem: () => null,
      setItem: (key: string) => {
        writes.push(`session:${key}`);
      },
    });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("sends saved rules with the first message of a thread", () => {
    writeInstructions(PROJECT, RULES);
    const sent = applyToFirstMessage(PROJECT, "Fix the login", true);
    expect(sent).toContain(RULES);
    expect(sent).toContain("Fix the login");
    expect(sent.startsWith("----- Project instructions -----")).toBe(true);
    expect(sent).toContain("----- End project instructions -----");
    expect(sent.indexOf(RULES)).toBeLessThan(sent.indexOf("Fix the login"));
  });

  it("leaves later messages unchanged", () => {
    writeInstructions(PROJECT, RULES);
    expect(applyToFirstMessage(PROJECT, "Now add tests", false)).toBe("Now add tests");
  });

  it("is a no-op when instructions are empty", () => {
    expect(applyToFirstMessage(PROJECT, "Fix the login", true)).toBe("Fix the login");
    writeInstructions(PROJECT, "   \n");
    expect(readInstructions(PROJECT)).toBe("");
    expect(applyToFirstMessage(PROJECT, "Fix the login", true)).toBe("Fix the login");
  });

  it("keeps rules per project and writes only localStorage", () => {
    writeInstructions(PROJECT, RULES);
    writeInstructions(OTHER, "Use metric units.");
    expect(readInstructions(PROJECT)).toBe(RULES);
    expect(readInstructions(OTHER)).toBe("Use metric units.");
    expect(applyToFirstMessage(OTHER, "Hello", true)).toContain("Use metric units.");
    expect(applyToFirstMessage(OTHER, "Hello", true)).not.toContain(RULES);

    const writesAfterSave = writes.length;
    applyToFirstMessage(PROJECT, "Fix the login", true);
    applyToFirstMessage(PROJECT, "Follow up", false);
    expect(writes.length).toBe(writesAfterSave);

    expect(writes.length).toBeGreaterThan(0);
    expect(writes.every((key) => key === STORAGE_KEY)).toBe(true);
    expect([...values.keys()]).toEqual([STORAGE_KEY]);
  });
});
