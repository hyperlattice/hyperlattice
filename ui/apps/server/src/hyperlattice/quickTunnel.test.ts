/** The public address, with a stand-in for cloudflared: nothing is opened to the outside. */
import * as fs from "node:fs/promises";
import * as Http from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import * as path from "node:path";
import * as RelayClient from "@t3tools/shared/relayClient";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as ManagedRuntime from "effect/ManagedRuntime";
import { afterEach, beforeEach, expect, it } from "vite-plus/test";

import * as ServerConfig from "../config.ts";
import { layer, QuickTunnel } from "./quickTunnel.ts";

/** Node loads this before it would look for a script. The host it reports names the gate's port. */
const stand = (folder: string) => `
const { appendFileSync } = require("node:fs");
require("node:module").runMain = () => {};
appendFileSync(${JSON.stringify(path.join(folder, "started"))}, process.pid + "\\n");
setInterval(() => {}, 1000);
if (!process.env.HL_TEST_SILENT) {
  const port = new URL(process.argv.at(-1)).port;
  console.error("https://p-" + port + ".trycloudflare.com Registered tunnel connection");
}`;

const options = process.env.NODE_OPTIONS;
let folder: string;
let server: Http.Server;
let asked: string[];
let runtime: ManagedRuntime.ManagedRuntime<QuickTunnel, never>;

const started = async () =>
  (await fs.readFile(path.join(folder, "started"), "utf8").catch(() => ""))
    .split("\n")
    .filter(Boolean)
    .map(Number);
const runs = (pid: number) => {
  try {
    return process.kill(pid, 0);
  } catch {
    return false;
  }
};
const open = () =>
  runtime.runPromise(Effect.flatMap(QuickTunnel, (tunnel) => tunnel.open(Effect.succeed(true))));

beforeEach(async () => {
  folder = await fs.mkdtemp(path.join(tmpdir(), "hl-tunnel-"));
  asked = [];
  server = Http.createServer((request, response) => {
    asked.push(`${request.method} ${request.url}`);
    response.end("ok");
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const script = path.join(folder, "stand.cjs");
  await fs.writeFile(script, stand(folder));
  process.env.NODE_OPTIONS = `--require ${JSON.stringify(script.replaceAll("\\", "/"))}`;
  runtime = ManagedRuntime.make(
    layer.pipe(
      Layer.provide(
        Layer.mergeAll(
          Layer.succeed(RelayClient.RelayClient, {
            resolve: Effect.succeed({ status: "available", executablePath: process.execPath }),
          } as unknown as RelayClient.RelayClientShape),
          Layer.succeed(ServerConfig.ServerConfig, {
            stateDir: folder,
            port: (server.address() as AddressInfo).port,
          } as ServerConfig.ServerConfig["Service"]),
        ),
      ),
    ),
  );
});
afterEach(async () => {
  if (options === undefined) delete process.env.NODE_OPTIONS;
  else process.env.NODE_OPTIONS = options;
  delete process.env.HL_TEST_SILENT;
  await runtime.dispose();
  server.close();
  server.closeAllConnections();
  await fs.rm(folder, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
});

it("opens once for all that need it, and passes only public paths", async () => {
  const [host, same] = await Promise.all([open(), open()]);
  expect(same).toBe(host);
  expect(await started()).toHaveLength(1);
  const port = Number(/^p-(\d+)\./.exec(host)?.[1]);
  /** `fetch` would tidy up the path first. */
  const status = (at: string, method = "POST") =>
    new Promise<number | undefined>((resolve, reject) => {
      Http.request({ host: "127.0.0.1", port, path: at, method }, (reply) => {
        reply.resume();
        resolve(reply.statusCode);
      })
        .on("error", reject)
        .end();
    });
  const bot = "/api/hyperlattice/bot";
  expect(await status(`${bot}/abc-_1`)).toBe(200);
  expect(asked).toEqual([`POST ${bot}/abc-_1`]);
  expect(await status(`${bot}/abc`, "OPTIONS")).toBe(404);
  for (const at of [
    "/",
    "/api/hyperlattice/rooms",
    "/api/hyperlattice/%62ot/abc",
    "http://127.0.0.1/api/hyperlattice/rooms",
    `/${bot}/abc`,
    `${bot}/abc/`,
    `${bot}/abc;/rooms`,
    `${bot}/../rooms`,
    `${bot}\\..\\rooms`,
    `${bot}/%2e%2e/rooms`,
    `${bot}/..%2frooms`,
    `${bot}/abc%2f..%2f..%2frooms`,
  ]) {
    expect([at, await status(at)]).toEqual([at, 404]);
  }
  expect(asked).toHaveLength(1);
}, 30_000);

it("doesn't outlive the server, even while it starts", async () => {
  process.env.HL_TEST_SILENT = "1";
  const opening = open().catch(() => "never opened");
  await expect.poll(started, { timeout: 20_000 }).toHaveLength(1);
  const [pid = 0] = await started();
  expect(runs(pid)).toBe(true);
  await runtime.dispose();
  await expect.poll(() => runs(pid), { timeout: 10_000 }).toBe(false);
  expect(await opening).toBe("never opened");
}, 40_000);
