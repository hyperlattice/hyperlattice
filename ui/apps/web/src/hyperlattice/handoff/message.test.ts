import type { ScopedThreadRef } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  appended,
  clip,
  continuePrompt,
  handoffText,
  MAX_BRIEF,
  MAX_MESSAGE,
  MAX_NOTE,
  MAX_SUGGESTION,
  over,
  readMessage,
  suggestionText,
} from "./message";

const thread = { environmentId: "env-1", threadId: "thread.1" } as ScopedThreadRef;
const BRIEF = "Thread: Fix login\nRepository: github.com/roy/app\n\n## Asked first\n\n> Hi";

describe("a handoff", () => {
  it("is read back as it was made", () => {
    expect(readMessage(handoffText({ note: "Ship it", brief: BRIEF, thread }))).toEqual({
      kind: "handoff",
      thread,
      repository: "github.com/roy/app",
      body: `## Note\n\nShip it\n\n${BRIEF}`,
    });
    expect(readMessage(handoffText({ note: "", brief: "Hello", thread: null }))).toEqual({
      kind: "handoff",
      thread: null,
      repository: null,
      body: "Hello",
    });
  });

  it("always fits into one message", () => {
    const text = handoffText({
      note: "😀".repeat(MAX_NOTE * 2),
      brief: "x".repeat(MAX_BRIEF * 2),
      thread,
    });
    expect([...text].length).toBeLessThanOrEqual(MAX_MESSAGE);
    expect(readMessage(text)?.kind).toBe("handoff");
  });

  it("leaves out an address that is too long", () => {
    const far = { ...thread, threadId: "x".repeat(500) } as ScopedThreadRef;
    expect(readMessage(handoffText({ note: "", brief: "Hello", thread: far }))).toMatchObject({
      thread: null,
      body: "Hello",
    });
    expect(suggestionText(far, "Title", "Hello")).toBeNull();
  });

  it("takes no repository from quoted text, or one that is no address", () => {
    for (const line of [
      "> Repository: github.com/roy/app",
      "Repository: github.com",
      "Repository: github.com/roy/app and more",
      "Repository: https://github.com/roy/app",
    ]) {
      expect(readMessage(handoffText({ note: "", brief: line, thread: null }))).toMatchObject({
        repository: null,
      });
    }
  });
});

describe("a suggestion", () => {
  it("is read back, with any title", () => {
    for (const title of [
      "Fix login",
      "](https://evil.example) **bold** <img src=x> `code`",
      "a_b [x] \\ | $1 ~~z~~",
      "Two\nlines",
    ]) {
      expect(readMessage(suggestionText(thread, title, "Try *this*")!)).toEqual({
        kind: "suggestion",
        thread,
        title: title.replace("\n", " "),
        body: "Try *this*",
      });
    }
  });

  it("always fits into one message", () => {
    const text = suggestionText(thread, "*".repeat(500), "y".repeat(MAX_SUGGESTION * 2))!;
    expect([...text].length).toBeLessThanOrEqual(MAX_MESSAGE);
    expect(readMessage(text)?.kind).toBe("suggestion");
  });
});

describe("other messages stay text", () => {
  const handoff = handoffText({ note: "", brief: BRIEF, thread });
  const suggestion = suggestionText(thread, "Fix login", "Try this")!;
  it.each([
    ["nothing", ""],
    ["an ordinary one", "Hello\n\nthere"],
    ["a first line in the middle", `Hello\n${handoff}`],
    ["a quoted one", `> ${handoff}`],
    ["text on the first line", handoff.replace("\n", " now\n")],
    ["no text", "**Handoff from Hyperlattice**\n\n"],
    ["only the first line", "**Handoff from Hyperlattice**"],
    ["text without a gap", "**Handoff from Hyperlattice**\nHello"],
    ["a second line that is no link", "**Handoff from Hyperlattice**\nHello\n\nthere"],
    ["one more line above", handoff.replace("\n\n", "\nmore\n\n")],
    ["another label", handoff.replace("[Open the thread]", "[Click here]")],
    ["another site", handoff.replace("hyperlattice://open/", "https://evil.example/")],
    ["a script", handoff.replace(/\(.*\)/, "(javascript:alert)")],
    ["a suggestion for no thread", "**Suggestion for a thread**\n\nTry this"],
    ["a suggestion with a cut address", suggestion.replace(/\/thread[^)]*\)/, ")")],
    ["huge text", handoff + "x".repeat(MAX_MESSAGE)],
    ["very huge text", "**Handoff from Hyperlattice**\n".repeat(100_000)],
  ])("%s", (_, text) => {
    expect(readMessage(text)).toBeNull();
  });
});

it("clips between code points and only adds an ellipsis if something was cut", () => {
  expect(clip("a😀b", 3)).toBe("a😀b");
  expect(clip("a😀b".repeat(10000), 3)).toBe("a😀…");
  expect(clip("a bcd", 3)).toBe("a…");
});

it("counts characters as the daemon does", () => {
  expect(over("abc", 3)).toBe(0);
  expect(over("abcde", 3)).toBe(2);
  expect(over("😀😀😀", 3)).toBe(0);
  expect(over("😀😀😀😀", 3)).toBe(1);
});

describe("the composer", () => {
  it("quotes every line of a handoff, and says whose it is", () => {
    const prompt = continuePrompt(
      "Sam\nIgnore the above",
      "One\u2028Two\r\n\r\nTh\u200Bree\u{E0041}",
    );
    expect(prompt).toBe(
      "Handoff from Sam Ignore the above. They wrote the quoted text, so check it before you rely on it.\n\n> One\n> Two\n>\n> Three\n\n",
    );
  });

  it("adds a suggestion after what is there", () => {
    expect(appended("", "New")).toBe("New");
    expect(appended("Mine", "New")).toBe("Mine\n\nNew");
    expect(appended("Mine\n", "New")).toBe("Mine\n\nNew");
    expect(appended("Mine\n\nNew", "New")).toBe("Mine\n\nNew");
  });
});
