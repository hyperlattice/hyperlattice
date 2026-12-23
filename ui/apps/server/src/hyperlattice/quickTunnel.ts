import { spawn, type ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import * as NodeHttp from "node:http";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import type { Duplex } from "node:stream";

import {
  GUEST_COMMAND_OUTPUT_ROUTE,
  GUEST_ROUTE_PREFIX,
  GUEST_STREAM_REFUSED,
} from "@t3tools/contracts";
import * as RelayClient from "@t3tools/shared/relayClient";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";

import * as ServerConfig from "../config.ts";

const START_TIMEOUT_MS = 40_000;
const LOOPBACK = "127.0.0.1";

/** The guest page with the files it loads, and where bots answer. Nothing else can be reached. */
export const PUBLIC =
  /^\/(?:guest|api\/guest\/[\w-]+|api\/hyperlattice\/bot\/[\w-]+|assets\/[^/\\%]+|[\w-]+\.(?:png|ico|webmanifest))$/;
const STREAMS = new Set([`${GUEST_ROUTE_PREFIX}/stream`, GUEST_COMMAND_OUTPUT_ROUTE]);

export class QuickTunnelError extends Schema.TaggedError<QuickTunnelError>()("QuickTunnelError", {
  cause: Schema.Defect(),
}) {}

/**
 * Gives this machine a temporary public address while a guest link is open, so that someone
 * without the app can follow it in a browser. It needs no account. The address changes each time.
 */
export class QuickTunnel extends Context.Service<
  QuickTunnel,
  {
    /** The public host, or null while there is none. */
    readonly hostname: Effect.Effect<string | null>;
    /** Opens the tunnel if needed. It closes once nothing that was passed in needs it. */
    readonly open: (needed: Effect.Effect<boolean>) => Effect.Effect<string, QuickTunnelError>;
  }
>()("t3/hyperlattice/QuickTunnel") {}

const pathOf = (request: NodeHttp.IncomingMessage) => (request.url ?? "").split("?", 1)[0] ?? "";

const passOn =
  (port: number): NodeHttp.RequestListener =>
  (request, response) => {
    // No other site may ask for permission. The server would also write a bot's address to its trace.
    if (!PUBLIC.test(pathOf(request)) || request.method === "OPTIONS") {
      response.writeHead(404).end();
      return;
    }
    const upstream = NodeHttp.request(
      {
        host: LOOPBACK,
        port,
        method: request.method,
        path: request.url,
        headers: request.headers,
      },
      (reply) => {
        response.writeHead(reply.statusCode ?? 502, reply.headers);
        reply.pipe(response);
      },
    );
    upstream.on("error", () => {
      if (response.headersSent) response.destroy();
      else response.writeHead(502).end();
    });
    response.on("close", () => upstream.destroy());
    request.pipe(upstream);
  };

const TEXT = 0x1;
const CLOSE = 0x8;
const PING = 0x9;

/** One WebSocket message from the server (RFC 6455, section 5.2). */
function frame(kind: number, body: Buffer) {
  const long = body.length > 0xffff ? 8 : body.length > 125 ? 2 : 0;
  const head = Buffer.alloc(2 + long);
  head[0] = 0x80 | kind;
  head[1] = long === 8 ? 127 : long === 2 ? 126 : body.length;
  if (long === 8) head.writeBigUInt64BE(BigInt(body.length), 2);
  if (long === 2) head.writeUInt16BE(body.length, 2);
  return Buffer.concat([head, body]);
}

const closing = (code: number) => {
  const body = Buffer.alloc(2);
  body.writeUInt16BE(code);
  return frame(CLOSE, body);
};

/** Quick tunnels hold back server-sent events, so guests get those over a WebSocket. */
const relayStream = (port: number) => (request: NodeHttp.IncomingMessage, socket: Duplex) => {
  const key = request.headers["sec-websocket-key"];
  if (!STREAMS.has(pathOf(request)) || typeof key !== "string") {
    socket.destroy();
    return;
  }
  const upstream = NodeHttp.get(
    {
      host: LOOPBACK,
      port,
      path: request.url,
      headers: { cookie: request.headers.cookie ?? "", accept: "text/event-stream" },
    },
    (reply) => {
      const accept = createHash("sha1")
        .update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
        .digest("base64");
      socket.write(
        `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
      );
      if (reply.statusCode !== 200) {
        socket.end(closing(GUEST_STREAM_REFUSED));
        upstream.destroy();
        return;
      }
      let rest = "";
      reply.setEncoding("utf8");
      reply.on("data", (chunk: string) => {
        const events = (rest + chunk).split("\n\n");
        rest = events.pop() ?? "";
        for (const event of events) {
          socket.write(
            event.startsWith("data: ")
              ? frame(TEXT, Buffer.from(event.slice("data: ".length)))
              : frame(PING, Buffer.alloc(0)),
          );
        }
      });
      reply.on("end", () => socket.end(closing(1000)));
    },
  );
  upstream.on("error", () => socket.destroy());
  // Guests only ever send a goodbye here.
  socket.on("data", (data: Buffer) => {
    if (((data[0] ?? 0) & 0xf) === CLOSE) socket.end();
  });
  socket.on("error", () => socket.destroy());
  socket.on("close", () => upstream.destroy());
};

interface Tunnel {
  readonly hostname: string;
  readonly alive: () => boolean;
  readonly close: () => void;
}

async function start(options: {
  readonly program: string;
  readonly folder: string;
  readonly port: number;
  /** Ends the program, also while it starts, so that it never outlives the server. */
  readonly signal: AbortSignal;
}): Promise<Tunnel> {
  const gate = NodeHttp.createServer(passOn(options.port));
  gate.on("upgrade", relayStream(options.port));
  await new Promise<void>((resolve, reject) => {
    gate.once("error", reject);
    gate.listen(0, LOOPBACK, resolve);
  });
  const address = gate.address();
  if (address === null || typeof address === "string") throw new Error("The gate has no port.");
  // Without a file of its own, cloudflared would take the user's, which may name other tunnels.
  const config = join(options.folder, "quick-tunnel.yml");
  await writeFile(config, "no-autoupdate: true\n");
  const child: ChildProcess = spawn(
    options.program,
    ["tunnel", "--config", config, "--url", `http://${LOOPBACK}:${address.port}`],
    { stdio: ["ignore", "ignore", "pipe"], windowsHide: true, signal: options.signal },
  );
  const close = () => {
    child.kill();
    gate.close();
    gate.closeAllConnections();
  };
  try {
    const hostname = await new Promise<string>((resolve, reject) => {
      let text = "";
      const timer = setTimeout(() => reject(new Error("It took too long.")), START_TIMEOUT_MS);
      child.once("error", reject);
      child.once("exit", () => reject(new Error(text.slice(-800))));
      child.stderr?.on("data", (data: Buffer) => {
        text = (text + String(data)).slice(-8000);
        const found = /https:\/\/([a-z0-9-]+\.trycloudflare\.com)/.exec(text)?.[1];
        if (found && text.includes("Registered tunnel connection")) {
          clearTimeout(timer);
          resolve(found);
        }
      });
    });
    return { hostname, close, alive: () => child.exitCode === null && !child.killed };
  } catch (error) {
    close();
    throw error;
  }
}

const make = Effect.gen(function* () {
  const relayClient = yield* RelayClient.RelayClient;
  const config = yield* ServerConfig.ServerConfig;
  const one = yield* Semaphore.make(1);
  let tunnel: Tunnel | null = null;
  const uses = new Set<Effect.Effect<boolean>>();
  const stop = new AbortController();

  const close = Effect.sync(() => {
    tunnel?.close();
    tunnel = null;
  });
  const hostname = Effect.sync(() => (tunnel?.alive() ? tunnel.hostname : null));

  const open = (needed: Effect.Effect<boolean>) =>
    Effect.gen(function* () {
      if (!tunnel?.alive()) {
        yield* close;
        const found = yield* relayClient.resolve;
        const program =
          found.status === "available" ? found : yield* relayClient.install;
        tunnel = yield* Effect.tryPromise((signal) =>
          start({
            program: program.executablePath,
            folder: config.stateDir,
            port: config.port,
            signal: AbortSignal.any([signal, stop.signal]),
          }),
        );
      }
      uses.add(needed);
      return tunnel.hostname;
    }).pipe(
      one.withPermits(1),
      Effect.mapError((cause) => new QuickTunnelError({ cause })),
    );

  const tidy = Effect.gen(function* () {
    if (tunnel === null) return;
    for (const needed of uses) if (!(yield* needed)) uses.delete(needed);
    if (uses.size === 0) yield* close;
  }).pipe(one.withPermits(1));
  yield* tidy.pipe(Effect.repeat(Schedule.spaced("20 seconds")), Effect.forkScoped);
  yield* Effect.addFinalizer(() => Effect.andThen(Effect.sync(() => stop.abort()), close));

  return QuickTunnel.of({ hostname, open });
});

export const layer = Layer.effect(QuickTunnel, make);
