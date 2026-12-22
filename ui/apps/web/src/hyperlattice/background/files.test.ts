import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import { FileProblem, isKept, keepFile, readFile, typeOf } from "./files";

const MB = 1024 * 1024;

describe("typeOf", () => {
  it("knows pictures, videos and text, by their ending if they have no type", () => {
    expect(typeOf({ name: "a", type: "image/gif", size: 1 })).toBe("image/gif");
    expect(typeOf({ name: "a.MP4", type: "", size: 1 })).toBe("video/mp4");
    expect(typeOf({ name: "logo.nfo", type: "", size: 1 })).toBe("text/plain");
  });

  it("says why a file can't be used", () => {
    const problem = (name: string, type: string, size: number) => () =>
      typeOf({ name, type, size });
    expect(problem("a.pdf", "application/pdf", 1)).toThrow(
      /^a\.pdf can't be a background\. Use a PNG/,
    );
    expect(problem("page.png", "text/html", 1)).toThrow(FileProblem);
    expect(problem("a.png", "image/png", 0)).toThrow("a.png is empty.");
    expect(problem("a.png", "image/png", 31 * MB)).toThrow(
      "a.png has 31 MB. An image can have up to 30 MB.",
    );
    expect(problem("a.webm", "video/webm", 151 * MB)).toThrow("A video can have up to 150 MB.");
    expect(problem("a.webm", "video/webm", 150 * MB)).not.toThrow();
  });
});

describe("keepFile", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("reads a text file as art", async () => {
    expect(await keepFile(new File(["/\\"], "a.txt", { type: "text/plain" }))).toEqual({
      kind: "text",
      text: "/\\",
    });
    await expect(keepFile(new File(["a\0b"], "a.txt", { type: "text/plain" }))).rejects.toThrow(
      FileProblem,
    );
  });

  it("holds a file until the app is closed when the browser can't store it", async () => {
    vi.stubGlobal("indexedDB", {
      open: () => {
        throw new Error("Storage is off");
      },
    });
    vi.stubGlobal(
      "Image",
      class {
        naturalWidth = 4;
        naturalHeight = 4;
        decode = async () => {};
      },
    );
    const own = await keepFile(new File(["jpeg"], "a.jpg", { type: "image/jpeg" }));
    if (own.kind === "text") throw new Error("It is a picture");
    expect(own).toMatchObject({ kind: "image", name: "a.jpg" });
    expect(isKept(own.id)).toBe(false);
    expect(await (await readFile(own.id))!.text()).toBe("jpeg");
  });
});
