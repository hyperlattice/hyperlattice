import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { classifyResource, extractResources, mergeResources } from "./extractResources";
import {
  attachToThread,
  detachFromThread,
  extrasOf,
  resetResourcesForTests,
  RESOURCES_KEY,
} from "./resources";

const kept = new Map<string, string>();
vi.stubGlobal("localStorage", {
  getItem: (key: string) => kept.get(key) ?? null,
  setItem: (key: string, value: string) => void kept.set(key, value),
});

beforeEach(() => {
  kept.clear();
  resetResourcesForTests();
});

describe("extractResources", () => {
  it("preserves first appearance across files and URLs in a message", () => {
    expect(extractResources(["notes.md https://example.com src/app.ts notes.md"])).toEqual([
      { kind: "file", value: "notes.md" },
      { kind: "url", value: "https://example.com" },
      { kind: "file", value: "src/app.ts" },
    ]);
  });

  it("collects unique http(s) URLs, newest last", () => {
    expect(
      extractResources([
        "See https://example.com/docs/changelog and https://example.com/docs/changelog.",
        "Ship notes at https://example.com/release-2-4_notes.",
      ]),
    ).toEqual([
      { kind: "url", value: "https://example.com/docs/changelog" },
      { kind: "url", value: "https://example.com/release-2-4_notes" },
    ]);
  });

  it("strips trailing punctuation and reads markdown destinations", () => {
    expect(
      extractResources([
        "Read (https://example.com/docs/changelog).",
        "Also [the notes](https://example.com/release-2-4_notes).",
      ]),
    ).toEqual([
      { kind: "url", value: "https://example.com/docs/changelog" },
      { kind: "url", value: "https://example.com/release-2-4_notes" },
    ]);
  });

  it("collects file-like paths and attachment names", () => {
    expect(
      extractResources(
        ["Updated src/app.ts and C:\\work\\notes.md.", "Then /tmp/out/report.pdf"],
        ["diagram.png", "https://example.com/asset"],
      ),
    ).toEqual([
      { kind: "file", value: "src/app.ts" },
      { kind: "file", value: "C:\\work\\notes.md" },
      { kind: "file", value: "/tmp/out/report.pdf" },
      { kind: "file", value: "diagram.png" },
      { kind: "url", value: "https://example.com/asset" },
    ]);
  });

  it("does not treat a URL path as a separate file", () => {
    expect(extractResources(["https://example.com/src/app.ts"])).toEqual([
      { kind: "url", value: "https://example.com/src/app.ts" },
    ]);
  });

  it("does not invent a local filename from a nonlocal or invalid file URI", () => {
    expect(
      extractResources([
        "Read file://example.invalid/shared/report.pdf and notes.md.",
        "Or [bad URI](file:///tmp/bad%FF.pdf) and /tmp/report.txt.",
        "file:////example.invalid/share/report.pdf file:///%2Fexample.invalid/share/report.pdf",
        "file:/tmp/bad%FF.pdf file:///%5Cexample.invalid/share/report.pdf",
        String.raw`file:\\example.invalid\share\report.pdf file:/\example.invalid/share/report.pdf`,
      ]),
    ).toEqual([
      { kind: "file", value: "notes.md" },
      { kind: "file", value: "/tmp/report.txt" },
    ]);
  });

  it("preserves correctly decoded local file URI paths", () => {
    expect(
      extractResources([
        "file://localhost/tmp/hello%20world.md file:///C:/work/report.pdf",
      ]),
    ).toEqual([
      { kind: "file", value: "/tmp/hello world.md" },
      { kind: "file", value: "C:/work/report.pdf" },
    ]);
  });

  it("ignores incomplete schemes and empty text", () => {
    expect(extractResources(["https://", "no links here", ""])).toEqual([]);
  });
});

describe("classifyResource", () => {
  it("accepts a URL or a path and rejects the rest", () => {
    expect(classifyResource("  https://example.com/docs  ")).toEqual({
      kind: "url",
      value: "https://example.com/docs",
    });
    expect(classifyResource("src/lib.ts")).toEqual({ kind: "file", value: "src/lib.ts" });
    expect(classifyResource("https://")).toBeNull();
    expect(classifyResource("file://example.invalid/shared/report.pdf")).toBeNull();
    expect(classifyResource("file:/tmp/bad%FF.pdf")).toBeNull();
    expect(classifyResource("file:////example.invalid/share/report.pdf")).toBeNull();
    expect(classifyResource("file:///%2Fexample.invalid/share/report.pdf")).toBeNull();
    expect(classifyResource(String.raw`file:\\example.invalid\share\report.pdf`)).toBeNull();
    expect(classifyResource("file://localhost/tmp/hello%20world.md")).toEqual({
      kind: "file",
      value: "/tmp/hello world.md",
    });
    expect(classifyResource("javascript:alert(1)")).toBeNull();
    expect(classifyResource("")).toBeNull();
  });
});

describe("attach", () => {
  it("keeps extras per thread under hyperlattice:resources:v1", () => {
    expect(attachToThread("env/a", "https://example.com/docs")).toEqual({
      kind: "url",
      value: "https://example.com/docs",
    });
    expect(attachToThread("env/a", "notes.md")).toEqual({ kind: "file", value: "notes.md" });
    expect(attachToThread("env/b", "https://example.com/other")).toEqual({
      kind: "url",
      value: "https://example.com/other",
    });
    expect(extrasOf("env/a")).toEqual([
      { kind: "url", value: "https://example.com/docs" },
      { kind: "file", value: "notes.md" },
    ]);
    expect(extrasOf("env/b")).toEqual([{ kind: "url", value: "https://example.com/other" }]);
    expect(kept.get(RESOURCES_KEY)).toContain("env/a");
    expect(JSON.parse(kept.get(RESOURCES_KEY) ?? "{}")).toMatchObject({
      "env/a": [
        { kind: "url", value: "https://example.com/docs" },
        { kind: "file", value: "notes.md" },
      ],
    });
  });

  it("does not store the same extra twice, or a value that is not a URL or path", () => {
    attachToThread("env/a", "https://example.com/docs");
    expect(attachToThread("env/a", "https://example.com/docs")).toEqual({
      kind: "url",
      value: "https://example.com/docs",
    });
    expect(extrasOf("env/a")).toHaveLength(1);
    expect(attachToThread("env/a", "not a resource")).toBeNull();
    expect(extrasOf("env/a")).toHaveLength(1);
  });

  it("starts empty when the store cannot be read", () => {
    kept.set(RESOURCES_KEY, "{");
    resetResourcesForTests();
    expect(extrasOf("env/a")).toEqual([]);
  });

  it("drops an extra from one thread only", () => {
    attachToThread("env/a", "notes.md");
    attachToThread("env/b", "notes.md");
    detachFromThread("env/a", "notes.md");
    expect(extrasOf("env/a")).toEqual([]);
    expect(extrasOf("env/b")).toEqual([{ kind: "file", value: "notes.md" }]);
  });
});

describe("mergeResources", () => {
  it("lists extracted items, then extras the thread did not already mention", () => {
    expect(
      mergeResources(
        [{ kind: "url", value: "https://example.com/docs" }],
        [
          { kind: "url", value: "https://example.com/docs" },
          { kind: "file", value: "notes.md" },
        ],
      ),
    ).toEqual([
      { kind: "url", value: "https://example.com/docs" },
      { kind: "file", value: "notes.md" },
    ]);
  });
});
