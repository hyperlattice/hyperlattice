import { beforeEach, expect, it, vi } from "vite-plus/test";

import { lastRows, rememberRows } from "./lastRows";
import { type Machine, recentIn } from "./recentThreads";

const KEY = "hyperlattice:recent:v1";
const kept = new Map<string, string>();
vi.stubGlobal("localStorage", {
  getItem: (key: string) => kept.get(key) ?? null,
  setItem: (key: string, value: string) => void kept.set(key, value),
});
beforeEach(() => kept.clear());

const machines: Machine[] = [
  { id: "here", name: "Studio PC", owner: null, online: true },
  { id: "sam", name: "Sam's Mac", owner: "Sam", online: true },
];
const rowsAt = (at: string) =>
  recentIn(
    ["here", "sam"].map((machine) => ({
      id: machine,
      machine,
      native_id: machine,
      title: `On ${machine}`,
      tool: "codex",
      state: "working",
      cwd: "/code/garden",
      updated_at: at,
    })),
    machines,
    [],
    Date.parse(at),
  );

it("remembers your rows, not those of others, nor that they work", () => {
  // The daemon writes nanoseconds.
  const at = new Date().toISOString().replace("Z", "456789Z");
  const rows = rowsAt(at);
  expect(rows).toHaveLength(2);
  rememberRows(rows, machines);
  expect(kept.get(KEY)).not.toContain("On sam");
  expect(lastRows()).toMatchObject([{ title: "On here", at, busy: false, needs: null }]);
});

it("keeps the first 30 of your rows in order even with peers interleaved", () => {
  const [here, peer] = rowsAt(new Date().toISOString());
  const yours = Array.from({ length: 31 }, (_, i) => ({
    ...here!,
    key: String(i),
    needs: "you",
  }));
  rememberRows(
    yours.flatMap((entry) => [peer!, entry]),
    machines,
  );
  expect(lastRows()).toEqual(
    yours.slice(0, 30).map(({ nativeId: _, ...entry }) => ({ ...entry, busy: false, needs: null })),
  );
});

it("drops rows that are too old by now", () => {
  rememberRows(rowsAt(new Date(Date.now() - 8 * 24 * 60 * 60 * 1000).toISOString()), machines);
  expect(kept.has(KEY)).toBe(true);
  expect(lastRows()).toEqual([]);
});

it("starts empty when what it kept can't be read", () => {
  for (const bad of ["{", "null", '[{"key":"a"}]', "[1]"]) {
    kept.set(KEY, bad);
    expect(lastRows()).toEqual([]);
  }
});
