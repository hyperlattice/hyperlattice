import * as fs from "node:fs/promises";
import { tmpdir } from "node:os";
import * as path from "node:path";
import {
  AuthOrchestrationReadScope,
  AuthSessionId,
  AuthStandardClientScopes,
  POOL_MAX_BYTES,
  POOL_MAX_FILES,
  PoolName,
  type PoolTheme,
} from "@t3tools/contracts";
import { afterEach, beforeEach, describe, expect, it } from "vite-plus/test";
import { poolAccess } from "./pool.ts";
import { inspectFiles, readSkill } from "./poolFiles.ts";
import { makePool } from "./poolStore.ts";

const name = PoolName.make("example");
const file = (path: string, text: string) => ({
  path,
  content: Buffer.from(text).toString("base64"),
});
const instructions = file(
  "SKILL.md",
  "---\nname: example\ndescription: Run checks\n---\nRead this.",
);
const script = file("scripts/check.ts", "console.log(1)");
const v1 = inspectFiles(name, [script, instructions]).skill;
const v2 = inspectFiles(name, [instructions, file(script.path, "console.log(2)")]).skill;
const add = { skill: v1, from: "Ana", replaces: null };
const update = { ...add, skill: v2, replaces: v1.digest };

describe("pool access", () => {
  const guest = {
    sessionId: AuthSessionId.make("1"),
    subject: "hyperlattice-guest:abc",
    method: "bearer-access-token",
    scopes: [],
  } as const;
  const grant = { ...guest, scopes: [AuthOrchestrationReadScope] } as const;

  it("requires a matching active link grant despite intentionally empty HTTP scopes", () => {
    expect(poolAccess("offered", guest, [grant])).toBe("guest");
    expect(poolAccess("skill", guest, [grant])).toBe("guest");
    expect(poolAccess("offered", guest, [])).toBeNull();
    expect(poolAccess("offered", guest, [{ ...grant, subject: "other" }])).toBeNull();
    expect(
      poolAccess("skill", guest, [{ ...grant, sessionId: AuthSessionId.make("2") }]),
    ).toBeNull();
    expect(poolAccess("skill", guest, [guest])).toBeNull();
  });

  it("reserves the private list, sharing and installation for owners", () => {
    for (const route of ["mine", "add", "offer"] as const) {
      const owner = { ...guest, scopes: AuthStandardClientScopes, subject: "one-time-token" };
      expect(poolAccess(route, owner, [])).toBe("owner");
      expect(poolAccess(route, { ...owner, scopes: grant.scopes }, [])).toBeNull();
      expect(poolAccess(route, { ...guest, scopes: AuthStandardClientScopes }, [grant])).toBeNull();
    }
  });
});

describe("skill transfer", () => {
  let home: string;
  let destination: string;
  let pool: ReturnType<typeof makePool>;

  beforeEach(async () => {
    home = await fs.realpath(await fs.mkdtemp(path.join(tmpdir(), "hl-pool-")));
    destination = path.join(home, ".agents", "skills", name);
    pool = makePool(home, home);
  });

  afterEach(async () => {
    await fs.rm(home, { recursive: true, force: true });
  });

  it("keeps concurrent scans ordered and isolates failures to one skill", async () => {
    for (const suffix of [5, 2, 0, 4, 1, 3]) {
      const dir = destination + suffix;
      await fs.mkdir(dir, { recursive: true });
      await fs.writeFile(path.join(dir, "SKILL.md"), "example " + suffix);
    }
    const { skills } = await pool.mine();
    expect(skills.map((s) => s.name)).toEqual([0, 1, 2, 3, 4, 5].map((i) => "example" + i));
    await pool.offer({ skills: [...skills].reverse(), themes: [] });
    await fs.writeFile(path.join(destination + "2", "SKILL.md"), "");
    expect((await pool.mine()).skills.filter((s) => s.problem)).toHaveLength(1);
    expect((await pool.offered()).skills.map((s) => s.name)).toEqual(
      [5, 4, 3, 1, 0].map((i) => "example" + i),
    );
  });

  it("publishes only explicitly reviewed bytes, fails closed on edits and persists revocation", async () => {
    await pool.add(add);
    expect(await pool.skill(name, true)).toEqual(v1);
    expect(await pool.offered()).toEqual({ skills: [], themes: [] });
    await expect(pool.skill(name, false)).rejects.toMatchObject({ status: 404 });
    await expect(pool.offer({ skills: [v2], themes: [] })).rejects.toMatchObject({ status: 409 });
    await pool.offer({ skills: [v1], themes: [] });
    expect(await makePool(home, home).skill(name, false)).toEqual(v1);
    expect((await pool.offered()).skills).toMatchObject([
      { name, digest: v1.digest, description: "Run checks" },
    ]);
    await fs.writeFile(path.join(destination, script.path), "console.log(2)");
    expect((await pool.mine()).skills[0]).toMatchObject({ offered: false, digest: v2.digest });
    expect((await pool.offered()).skills).toHaveLength(0);
    await expect(pool.skill(name, false)).rejects.toMatchObject({ status: 404 });
    await pool.offer({ skills: [v2], themes: [] });
    await pool.offer({ skills: [], themes: [] });
    await expect(makePool(home, home).skill(name, false)).rejects.toMatchObject({ status: 404 });
  });

  it("updates a matching install once, unshares it, and preserves local edits", async () => {
    await pool.add(add);
    await pool.offer({ skills: [v1], themes: [] });
    await expect(pool.add(add)).rejects.toMatchObject({ status: 409 });
    await pool.add(update);
    expect((await pool.mine()).skills[0]).toMatchObject({
      offered: false,
      added: { from: "Ana", digest: v2.digest },
    });
    expect((await pool.offered()).skills).toHaveLength(0);
    await expect(pool.add(update)).rejects.toMatchObject({ status: 409 });
    await fs.writeFile(path.join(destination, script.path), "my changes");
    await expect(pool.add({ ...add, replaces: v2.digest })).rejects.toMatchObject({ status: 409 });
    expect(await fs.readFile(path.join(destination, script.path), "utf8")).toBe("my changes");
  });

  it("never overwrites a personal skill or accepts bytes differing from the preview", async () => {
    await expect(pool.add({ ...add, skill: { ...v1, files: v2.files } })).rejects.toMatchObject({
      status: 409,
    });
    await fs.mkdir(destination, { recursive: true });
    await fs.writeFile(path.join(destination, "SKILL.md"), instructions.content, "base64");
    const local = await pool.skill(name, true);
    await expect(pool.add({ ...add, replaces: local.digest })).rejects.toMatchObject({
      status: 409,
    });
    expect(await pool.skill(name, true)).toEqual(local);
  });

  it("deduplicates aliases to one personal collection and never writes through a linked skill", async () => {
    const root = path.join(home, "skills");
    const source = path.join(home, "personal-skills", "global", name);
    await fs.mkdir(root);
    await fs.mkdir(source, { recursive: true });
    await fs.writeFile(path.join(source, "SKILL.md"), instructions.content, "base64");
    for (const agent of [".agents", ".claude"]) {
      await fs.mkdir(path.join(home, agent));
      await fs.symlink(root, path.join(home, agent, "skills"), "junction");
    }
    await fs.symlink(source, path.join(root, name), "junction");
    expect((await pool.mine()).skills).toMatchObject([{ name, problem: null }]);
    await expect(pool.add(add)).rejects.toMatchObject({ status: 409 });
    await fs.symlink(home, path.join(source, "outside"), "junction");
    await expect(readSkill(name, source)).rejects.toThrow("Links");
  });

  it("rejects a directory tree too large to read back after installation", () => {
    const deep = Array.from({ length: POOL_MAX_FILES - 1 }, (_, i) =>
      file("dir" + i + "/sub/file", "example"),
    );
    expect(() => inspectFiles(name, [instructions, ...deep])).toThrow();
  });

  it("blocks hidden, secret, ambiguous and unreviewable content", async () => {
    for (const path of [
      "../other",
      "/absolute",
      "a/../b",
      "foo\\bar",
      ".env.local",
      ".git/config",
      "secrets/a",
      "NUL.txt",
      "file:stream",
      "C:/temp",
      "a/aux",
      "a.pem",
      "a//b",
      "a./b",
    ]) {
      expect(() => inspectFiles(name, [instructions, file(path, "bad")])).toThrow();
    }
    for (const content of [
      "ghp_" + "A".repeat(35),
      "-----BEGIN OPENSSH PRIVATE KEY-----",
      "api_key='abcdefghijk'",
      "a\0b",
    ]) {
      expect(() => inspectFiles(name, [instructions, file("file", content)])).toThrow();
    }
    expect(() => inspectFiles(name, [instructions, file("skill.md", "another")])).toThrow();
    expect(() =>
      inspectFiles(name, [instructions, { path: "file", content: "[invalid]" }]),
    ).toThrow();
    expect(() =>
      inspectFiles(name, [instructions, file("data", "a".repeat(POOL_MAX_BYTES))]),
    ).toThrow();
    expect(() => inspectFiles(name, Array(POOL_MAX_FILES + 1).fill(instructions))).toThrow();
    await pool.add(add);
    await fs.link(path.join(destination, script.path), path.join(home, "alias"));
    expect((await pool.mine()).skills[0]?.problem).toContain("Links");
    await expect(pool.offer({ skills: [v1], themes: [] })).rejects.toThrow();
  });

  it("publishes only canonical theme colors, never custom CSS or unrelated fields", async () => {
    const theme: PoolTheme = {
      id: "slate",
      name: "Slate",
      file: {
        version: 1,
        id: "slate",
        name: "Slate",
        appearance: "dark",
        colors: { canvas: "#112233" },
        css: "body { display:none }",
        other: "private",
        managed: true,
        syntax: {},
      },
    };
    await pool.offer({ skills: [], themes: [theme] });
    const output = (await pool.offered()).themes[0]?.file;
    expect(Object.keys(output as object).sort()).toEqual([
      "appearance",
      "colors",
      "id",
      "name",
      "version",
    ]);
    expect(output).toMatchObject({ colors: { canvas: expect.stringMatching(/^oklch\(/) } });
    await expect(pool.offer({ skills: [], themes: [{ ...theme, file: {} }] })).rejects.toThrow();
    expect((await pool.offered()).themes[0]?.file).toEqual(output);
  });
});
