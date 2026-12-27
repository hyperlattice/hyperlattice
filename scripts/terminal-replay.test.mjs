// Run with Node 24. Load the private helper without starting the server or a PTY.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { test } from "node:test";

const source = readFileSync(new URL("../ui/apps/server/src/terminal/Manager.ts", import.meta.url), "utf8");
const helper = source.match(/function incrementalSnapshotHistory\([^]*?\n\}/)[0];
const replay = Function(stripTypeScriptTypes(helper) + "\nreturn incrementalSnapshotHistory;")();

function session() {
  const delta = (sequence, data, pendingAfter = false) => ({
    sequence, data, pendingAfter, byteLength: Buffer.byteLength(data),
  });
  return {
    sessionGeneration: "g",
    eventSequence: 15,
    outputDeltaBaseSequence: 2,
    outputDeltaEvictedThroughSequence: 5,
    outputDeltaBasePending: true,
    outputDeltaHead: 1,
    outputDeltas: [undefined, delta(7, "a"), delta(9, "", true), delta(11, "é"), delta(13, "z")],
    pendingHistoryControlSequence: "",
    outputDeltaTrailingHighSurrogate: false,
  };
}

test("evicted and pending boundaries apply through gaps until the next output", () => {
  const state = session();
  const expected = [null, null, null, null, null, null, null, "éz", "éz", null, null, "z", "z", "", "", "", null];
  assert.deepEqual(expected.map((_, cursor) => replay(state, cursor, "g")), expected);
  state.outputDeltaBasePending = false;
  assert.equal(replay(state, 4, "g"), null);
  assert.equal(replay(state, 5, "g", 4), "aéz");
  assert.equal(replay(state, 5, "g", 3), null);
  assert.equal(replay(state, 15, "stale"), null);
});

test("split surrogates, pending control sequences and unsafe tails force full snapshots", () => {
  const state = session();
  state.outputDeltas[3] = { sequence: 11, data: "\ud83d", byteLength: 3, pendingAfter: true };
  state.outputDeltas[4] = { sequence: 13, data: "\ude00", byteLength: 3, pendingAfter: false };
  assert.equal(replay(state, 7, "g"), "😀");
  assert.equal(replay(state, 12, "g"), null);
  state.outputDeltas[4].pendingAfter = true;
  assert.equal(replay(state, 7, "g"), null);
  assert.equal(replay(state, 14, "g"), null);
  state.outputDeltaTrailingHighSurrogate = true;
  assert.equal(replay(state, 15, "g"), null);
  state.outputDeltaTrailingHighSurrogate = false;
  state.pendingHistoryControlSequence = "\x1b[";
  assert.equal(replay(state, 15, "g"), null);
});
