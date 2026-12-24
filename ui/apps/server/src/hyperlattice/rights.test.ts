import * as fs from "node:fs";
import { tmpdir } from "node:os";
import * as path from "node:path";
import { expect, it, vi } from "vite-plus/test";

import { makeRightsReader } from "./rights.ts";

it("reads a file again only after it changed, and then at once", () => {
  const folder = fs.mkdtempSync(path.join(tmpdir(), "hl-rights-"));
  const file = path.join(folder, "rights.json");
  const decode = vi.fn((text: string) => JSON.parse(text) as string[]);
  const read = makeRightsReader("rights.json", decode);
  /** The daemon replaces the whole file too. */
  const write = (content: string[], age: number) => {
    fs.writeFileSync(`${file}.new`, JSON.stringify(content));
    const at = new Date(Date.now() - age);
    fs.utimesSync(`${file}.new`, at, at);
    fs.renameSync(`${file}.new`, file);
  };
  try {
    expect(() => read(folder)).toThrow("ENOENT");
    write(["claude"], 60_000);
    expect(read(folder)).toEqual(["claude"]);
    expect(read(folder)).toEqual(["claude"]);
    expect(decode).toHaveBeenCalledTimes(1);

    write(["cursor"], 60_000);
    expect(read(folder)).toEqual(["cursor"]);

    // A disk may give two quick changes the same time, so a fresh file is read every time.
    write([], 0);
    expect(read(folder)).toEqual([]);
    expect(read(folder)).toEqual([]);
    expect(decode).toHaveBeenCalledTimes(4);

    fs.rmSync(file);
    expect(() => read(folder)).toThrow("ENOENT");
  } finally {
    fs.rmSync(folder, { recursive: true });
  }
});
