// Node 24. Pass one or more candidate .ts files. No UI build or real clock required.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { basename } from "node:path";
import { pathToFileURL } from "node:url";
import { setImmediate as flush } from "node:timers/promises";
import { mock } from "node:test";

const plan = JSON.parse(readFileSync(new URL("design.json", import.meta.url), "utf8"));
const checks = [
  async (s) => {
    s.start(true);
    await s.tick(500);
    s.count(0);
    s.show(true);
    s.count(1);
  },
  async (s) => {
    s.start(false);
    s.count(1);
    await s.tick(500);
    s.count(1);
  },
  async (s) => {
    s.start(false);
    await s.tick(70);
    await s.finish();
    await s.tick(99);
    s.count(1);
    await s.tick(1);
    s.count(2);
  },
  async (s) => {
    s.start(false);
    await s.finish();
    await s.tick(99);
    s.show(false);
    await s.tick(500);
    s.count(1);
    s.show(true);
    s.count(2);
  },
  async (s) => {
    s.start(false);
    for (let i = 0; i < 1000; i++) {
      s.show(false);
      s.show(true);
    }
    s.count(1);
    await s.finish();
    s.count(2);
    await s.finish();
    await s.tick(99);
    s.count(2);
  },
  async (s) => {
    s.start(false);
    s.show(false);
    s.show(true);
    s.show(false);
    await s.finish();
    await s.tick(500);
    s.count(1);
    s.show(true);
    s.count(2);
  },
  async (s) => {
    s.start(false);
    await s.finish(true);
    await s.tick(99);
    s.count(1);
    await s.tick(1);
    s.count(2);
  },
  async (s) => {
    s.start(false);
    s.show(false);
    s.show(true);
    s.stop();
    await s.finish();
    s.show(false);
    s.show(true);
    await s.tick(500);
    s.count(1);
    s.start(false);
    await s.finish();
    s.stop();
    await s.tick(500);
    s.count(2);
  },
];

async function probe(whileShown, check) {
  const doc = new EventTarget();
  const errors = [];
  const onError = (error) => errors.push(error);
  let calls = 0;
  let pending;
  let stop;
  process.on("unhandledRejection", onError);
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    await check({
      start(hidden) {
        doc.hidden = hidden;
        stop = whileShown(() => {
          calls++;
          pending = Promise.withResolvers();
          return pending.promise;
        }, 100, doc);
      },
      show(visible) {
        doc.hidden = !visible;
        doc.dispatchEvent(new Event("visibilitychange"));
      },
      count: (expected) => assert.equal(calls, expected),
      tick(ms) {
        mock.timers.tick(ms);
        return flush();
      },
      finish(failed) {
        if (failed) pending.reject(new Error("read failed"));
        else pending.resolve();
        return flush();
      },
      stop: () => stop(),
    });
    assert.equal(errors.length, 0);
  } finally {
    stop?.();
    mock.timers.reset();
    process.off("unhandledRejection", onError);
  }
}

assert.equal(checks.length, plan.score.automated.length);
const files = process.argv.slice(2);
assert(files.length, "Pass at least one candidate file");
for (const file of files) {
  const { whileShown } = await import(pathToFileURL(file));
  const failed = [];
  for (const [i, check] of checks.entries()) {
    try {
      await probe(whileShown, check);
    } catch (error) {
      failed.push([plan.score.automated[i], error.message]);
    }
  }
  console.log(JSON.stringify({ file: basename(file), score: checks.length - failed.length, failed }));
  if (failed.length) process.exitCode = 1;
}
