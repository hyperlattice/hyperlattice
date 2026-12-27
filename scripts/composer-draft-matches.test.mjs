import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import test from "node:test";

// Exercise the atom callback without starting the browser or hydrating local storage.
const source = readFileSync(new URL("../ui/apps/web/src/composerDraftStore.ts", import.meta.url), "utf8");
const callback = source.split("const matchesAtom = Atom.make(")[1].split("const unsubscribeMatches")[0];
const identity = (value) => value;
const match = Function("input", "draftsAtom", "threadKeysAtom", "AsyncResult", "Option",
  "parseScopedThreadKey", "draftModelPickMatchesThread",
  "return " + stripTypeScriptTypes(callback.trim().slice(0, -2)));

test("reconciliation keeps the first ID per live snapshot and respects draft gates", () => {
  const draftsByThreadKey = {};
  const draftThreadsByThreadKey = {};
  const threads = [];
  const shells = {};
  const pending = new Set(["pending"]);
  const add = (key, model = "selected") => {
    draftsByThreadKey[key] = { activeProvider: "p", modelSelectionByProvider: { p: "selected" } };
    threads.push({ id: key.split(":")[1], modelSelection: model });
  };
  // Tail-first probes cross the scan budget before the duplicate and missing IDs.
  for (let i = 99; i >= 0; i--) add("a:" + i);
  threads.reverse();
  add("a:duplicate", "old");
  threads.push({ id: "duplicate", modelSelection: "selected" });
  for (const id of ["pending", "local", "inactive", "stale", "missing"]) add("a:" + id);
  threads.pop();
  draftThreadsByThreadKey["a:local"] = {};
  draftsByThreadKey["a:inactive"].activeProvider = null;
  draftsByThreadKey["b:duplicate"] = draftsByThreadKey["a:duplicate"];
  shells.a = { status: "live", snapshot: { threads } };
  shells.b = { status: "live", snapshot: { threads: [{ id: "duplicate", modelSelection: "selected" }] } };
  const run = match({
    threadShellAtom: ({ threadId }) => ({ modelSelection: threadId === "stale" ? "old" : "selected" }),
    pendingThreadIdsAtom: () => pending,
    shellStateAtom: (id) => shells[id],
  }, { draftsByThreadKey, draftThreadsByThreadKey }, new Set(Object.keys(draftsByThreadKey)),
  { getOrElse: identity }, { getOrNull: identity }, (key) => {
    const [environmentId, threadId] = key.split(":");
    return { environmentId, threadId };
  }, Object.is);
  const expected = Object.entries(draftsByThreadKey).slice(0, 100);
  assert.deepEqual(run(identity), [...expected, ["b:duplicate", draftsByThreadKey["b:duplicate"]]]);
  shells.b.status = "cached";
  shells.a.snapshot = { threads: threads.filter((thread) => thread.modelSelection !== "old") };
  assert.deepEqual(run(identity), [...expected, ["a:duplicate", draftsByThreadKey["a:duplicate"]]]);
  shells.a.snapshot = null;
  assert.deepEqual(run(identity), []);
});

test("one early hit stays lazy and many tail hits have bounded row reads", () => {
  let reads = 0;
  const threads = Array.from({ length: 500 }, (_, i) => ({
    get id() { reads++; return String(i); },
    modelSelection: "selected",
  }));
  const draft = { activeProvider: "p", modelSelectionByProvider: { p: "selected" } };
  const draftsByThreadKey = { "a:0": draft };
  const run = match({
    threadShellAtom: () => threads[0],
    pendingThreadIdsAtom: () => new Set(),
    shellStateAtom: () => ({ status: "live", snapshot: { threads } }),
  }, { draftsByThreadKey, draftThreadsByThreadKey: {} }, { has: () => true },
  { getOrElse: identity }, { getOrNull: identity },
  (key) => ({ environmentId: "a", threadId: key.slice(2) }), Object.is);
  assert.equal(run(identity).length, 1);
  assert.equal(reads, 1);
  for (let i = 499; i >= 300; i--) draftsByThreadKey["a:" + i] = draft;
  assert.equal(run(identity).length, 201);
  assert.ok(reads < 40 * threads.length);
});
