// node benchmarks/daemon.mjs path/to/hyperlattice[.exe]
// Compare local desktop refreshes against the same daemon, with observation paused.
import { strict as assert } from "node:assert";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

if (!process.argv[2]) throw new Error("Pass the path to a built Hyperlattice CLI.");
const binary = resolve(process.argv[2]);
const temporary = resolve(tmpdir());
const root = mkdtempSync(join(temporary, "hyperlattice-latency-"));
const config = join(root, "config");
const data = join(root, "data");
const daemon = (action) =>
  execFileSync(binary, ["--config-dir", config, "--data-dir", data, "daemon", action], {
    cwd: root,
    windowsHide: true,
    timeout: 45_000,
  });

async function call(socket, id, method, params) {
  const response = once(socket, "message", { signal: AbortSignal.timeout(10_000) });
  socket.send(JSON.stringify({ id, method, params }));
  const [event] = await response;
  const { reply } = JSON.parse(event.data);
  assert.equal(reply?.id, id, `Unexpected response to ${method}`);
  return reply.result;
}

async function connect() {
  const endpoint = JSON.parse(readFileSync(join(data, "daemon", "endpoint.json"), "utf8"));
  const socket = new WebSocket(`ws://${endpoint.address}/`);
  try {
    await once(socket, "open", { signal: AbortSignal.timeout(5_000) });
    await call(socket, 1, "hello", { token: endpoint.token });
    return socket;
  } catch (error) {
    socket.close();
    throw error;
  }
}

function report(label, samples) {
  samples.sort((a, b) => a - b);
  const ms = (fraction) => samples[Math.ceil(samples.length * fraction) - 1].toFixed(3);
  console.log(`${label} (${samples.length} reads)  median ${ms(0.5)} ms  p95 ${ms(0.95)} ms`);
}

mkdirSync(config);
writeFileSync(join(config, "daemon.toml"), "paused = true\n");
try {
  daemon("start");
  const reused = await connect();
  try {
    const status = await call(reused, 2, "status");
    assert.equal(status.paused, true);
    const freshTimes = [];
    const reusedTimes = [];
    for (let i = 0; i < 55; i++) {
      const start = performance.now();
      const fresh = await connect();
      try {
        const machines = await call(fresh, 2, "machines");
        const middle = performance.now();
        const again = await call(reused, i + 3, "machines");
        const end = performance.now();
        assert.equal(machines[0].id, status.machine.id);
        assert.deepEqual(again, machines);
        if (i >= 5) {
          freshTimes.push(middle - start);
          reusedTimes.push(end - middle);
        }
      } finally {
        fresh.close();
      }
    }
    report("New authenticated connection", freshTimes);
    report("Reused connection", reusedTimes);
  } finally {
    reused.close();
  }
} finally {
  daemon("stop");
  assert.equal(dirname(resolve(root)), temporary);
  rmSync(root, { recursive: true, force: true, maxRetries: 3 });
}
