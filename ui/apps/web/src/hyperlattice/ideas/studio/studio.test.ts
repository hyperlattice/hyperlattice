import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  addComment,
  addReply,
  askAgentPrompt,
  commentKey,
  listComments,
  mermaidBlocks,
  resolveComment,
  searchStudioText,
  STUDIO_STORAGE_KEY,
  studioPath,
} from "./studio";

const stored = new Map<string, string>();

vi.stubGlobal("localStorage", {
  getItem: (key: string) => stored.get(key) ?? null,
  setItem: (key: string, value: string) => {
    stored.set(key, value);
  },
});

beforeEach(() => stored.clear());

describe("studio comments", () => {
  it("keys comments by file path and selected passage", () => {
    const path = studioPath("C:\\work\\docs", "notes/ada.md");
    expect(path).toBe("C:/work/docs/notes/ada.md");
    expect(commentKey(path, "  the nightly   build  ")).toBe(
      `${path}\0the nightly build`,
    );

    const first = addComment({
      path,
      passage: "the nightly build",
      body: "It could be an hour.",
    });
    const otherPassage = addComment({
      path,
      passage: "cache the diagram",
      body: "Keep the mermaid source.",
    });
    const otherFile = addComment({
      path: studioPath("C:/work/docs", "notes/other.md"),
      passage: "the nightly build",
      body: "Different file.",
    });

    expect(first).not.toBeNull();
    expect(listComments(path).map((comment) => comment.body)).toEqual([
      "It could be an hour.",
      "Keep the mermaid source.",
    ]);
    expect(listComments(path, "the nightly build").map((comment) => comment.id)).toEqual([
      first!.id,
    ]);
    expect(listComments(path, "  the nightly   build ")).toHaveLength(1);
    expect(listComments(path, "missing")).toEqual([]);
    expect(otherPassage).not.toBeNull();
    expect(otherFile).not.toBeNull();
    expect(stored.get(STUDIO_STORAGE_KEY)).toContain("It could be an hour.");
  });

  it("resolves a comment and records replies on that thread", () => {
    const path = studioPath("/repo", "README.md");
    const comment = addComment({
      path,
      passage: "Ada Demo",
      body: "Is 60 seconds enough?",
    });
    expect(comment).not.toBeNull();

    const replied = addReply(comment!.id, "The nightly build can cache it.", "agent");
    expect(replied?.replies).toHaveLength(1);
    expect(replied?.replies[0]?.author).toBe("agent");
    expect(replied?.replies[0]?.body).toBe("The nightly build can cache it.");

    const resolved = resolveComment(comment!.id);
    expect(resolved?.resolved).toBe(true);
    expect(listComments(path, "Ada Demo")[0]?.resolved).toBe(true);
    expect(resolveComment("missing")).toBeNull();
    expect(addReply("missing", "nope")).toBeNull();
  });

  it("ignores empty comments and a broken store", () => {
    expect(addComment({ path: "", passage: "x", body: "y" })).toBeNull();
    expect(addComment({ path: "a.md", passage: "  ", body: "y" })).toBeNull();
    expect(addComment({ path: "a.md", passage: "x", body: " " })).toBeNull();
    stored.set(STUDIO_STORAGE_KEY, "{");
    expect(listComments("a.md")).toEqual([]);
    stored.set(STUDIO_STORAGE_KEY, JSON.stringify({ comments: [{ id: 1 }] }));
    expect(listComments("a.md")).toEqual([]);
  });
});

describe("studio search", () => {
  const doc = [
    "# Ada Demo",
    "",
    "It could be an hour, and the nightly build can cache the diagram.",
    "",
    "```mermaid",
    "flowchart LR",
    "  Build --> Cache",
    "```",
    "",
    "Nightly notes.",
  ].join("\n");

  it("finds every case-insensitive match in document order", () => {
    const hits = searchStudioText(doc, "nightly");
    expect(hits).toHaveLength(2);
    expect(doc.slice(hits[0]!.start, hits[0]!.end).toLowerCase()).toBe("nightly");
    expect(doc.slice(hits[1]!.start, hits[1]!.end)).toBe("Nightly");
    expect(hits[0]!.start).toBeLessThan(hits[1]!.start);
  });

  it("returns no hits for an empty query or a miss", () => {
    expect(searchStudioText(doc, "")).toEqual([]);
    expect(searchStudioText(doc, "   ")).toEqual([]);
    expect(searchStudioText(doc, "absent")).toEqual([]);
    expect(searchStudioText("", "ada")).toEqual([]);
  });

  it("keeps original UTF-16 offsets and treats punctuation literally", () => {
    expect(searchStudioText("\u0130a.b axb", "a.b")).toEqual([{ start: 1, end: 4 }]);
  });

  it("does not overlap matches", () => {
    expect(searchStudioText("aaa", "aa")).toEqual([{ start: 0, end: 2 }]);
  });

  it("reads mermaid fences and builds the ask-agent prompt", () => {
    expect(mermaidBlocks(doc)).toEqual(["flowchart LR\n  Build --> Cache\n"]);
    expect(mermaidBlocks("# no diagram")).toEqual([]);
    expect(
      askAgentPrompt({
        path: "notes/ada.md",
        passage: "the nightly build",
        comment: "It could be an hour.",
      }),
    ).toContain("the nightly build");
  });
});
