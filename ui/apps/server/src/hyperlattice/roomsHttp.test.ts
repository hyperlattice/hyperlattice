/** The group chats over real HTTP: the owner's app on one side, a stand-in bot on the other. */
import { randomUUID } from "node:crypto";
import * as fs from "node:fs/promises";
import * as Http from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import * as path from "node:path";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import {
  AuthStandardClientScopes,
  BOT_PATH,
  BotId,
  type RoomAction,
  RoomId,
  RoomMessageId,
  type RoomPage,
  type Rooms,
  ROOMS_PATH,
} from "@t3tools/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as ManagedRuntime from "effect/ManagedRuntime";
import * as Tracer from "effect/Tracer";
import { HttpRouter, HttpServerResponse } from "effect/http";
import { afterEach, beforeEach, expect, it } from "vite-plus/test";

import { EnvironmentAuth } from "../auth/EnvironmentAuth.ts";
import * as ServerConfig from "../config.ts";
import { ProviderInstanceRegistry } from "../provider/ProviderInstanceRegistry.ts";
import { QuickTunnel } from "./quickTunnel.ts";
import { roomRouteLayer } from "./rooms.ts";

const BOT = BotId.make(randomUUID());
const ROOM = RoomId.make(randomUUID());
const KEY = "the-secret-key";

type Received = { event: string; message?: { text: string }; reply: { url: string } };

let folder: string;
let port: number;
let webhook: Http.Server;
let received: Received[];
/** What was logged and traced. */
let records: string[];
/** Who asked for a public address. */
let opened: Effect.Effect<boolean>[];
let stop: () => Promise<void>;
/** Stands in for Claude on this computer. */
let agent: { driverKind: string; auth: string; asked: { cwd: string; modelSelection: unknown }[] };

const listen = (server: Http.Server) =>
  new Promise<number>((resolve) =>
    server.listen(0, "127.0.0.1", () => resolve((server.address() as AddressInfo).port)),
  );
const close = (server: Http.Server) =>
  new Promise<void>((resolve) => {
    server.close(() => resolve());
    server.closeAllConnections();
  });

async function start() {
  const probe = Http.createServer();
  port = await listen(probe);
  await close(probe);
  const auth = {
    authenticateHttpRequest: ({ headers }: { headers: Record<string, string | undefined> }) =>
      headers.authorization === undefined
        ? Effect.fail("none")
        : Effect.succeed({
            subject: headers.authorization.slice("Bearer ".length),
            scopes: AuthStandardClientScopes,
          }),
  } as unknown as EnvironmentAuth["Service"];
  const services = Layer.mergeAll(
    Layer.succeed(EnvironmentAuth, auth),
    Layer.succeed(QuickTunnel, {
      hostname: Effect.succeed(null),
      open: (needed) =>
        Effect.sync(() => {
          opened.push(needed);
          return "stand-in.trycloudflare.com";
        }),
    }),
    Layer.succeed(ProviderInstanceRegistry, {
      getInstance: (id: string) =>
        Effect.succeed(
          id === "claudeAgent"
            ? {
                enabled: true,
                driverKind: agent.driverKind,
                snapshot: { getSnapshot: Effect.sync(() => ({ auth: { status: agent.auth } })) },
                textGeneration: {
                  generateTranscriptionPostProcessing: (input: (typeof agent.asked)[number]) =>
                    Effect.sync(() => {
                      agent.asked.push(input);
                      return { transcription: "On my own plan" };
                    }),
                },
              }
            : undefined,
        ),
    } as unknown as ProviderInstanceRegistry["Service"]),
    Layer.succeed(ServerConfig.ServerConfig, {
      port,
      stateDir: folder,
    } as ServerConfig.ServerConfig["Service"]),
    Logger.layer([
      Logger.map(Logger.formatStructured, (entry) => {
        records.push(JSON.stringify(entry));
      }),
    ]),
    Layer.succeed(
      Tracer.Tracer,
      Tracer.make({
        span: (options) => {
          const span = new Tracer.NativeSpan(options);
          const end = span.end.bind(span);
          span.end = (time, exit) => {
            end(time, exit);
            records.push(JSON.stringify([span.name, [...span.attributes]]));
          };
          return span;
        },
      }),
    ),
  );
  const runtime = ManagedRuntime.make(
    HttpRouter.serve(
      // The server answers any other GET with its own page.
      Layer.merge(roomRouteLayer, HttpRouter.add("GET", "*", HttpServerResponse.text("the app"))),
    ).pipe(
      Layer.provide(NodeHttpServer.layer(() => Http.createServer(), { port, host: "127.0.0.1" })),
      Layer.provide(services),
    ),
  );
  await runtime.runPromise(Effect.void);
  stop = () => runtime.dispose();
}

const ask = (url: string, init: RequestInit = {}, subject: string | null = "owner") =>
  fetch(`http://127.0.0.1:${port}${url}`, {
    ...init,
    headers: {
      ...(init.body ? { "content-type": "application/json" } : {}),
      ...(subject === null ? {} : { authorization: `Bearer ${subject}` }),
      ...(init.headers as Record<string, string>),
    },
  });
const act = (action: RoomAction) =>
  ask(ROOMS_PATH, { method: "POST", body: JSON.stringify(action) });
const say = (text: string) =>
  act({ do: "say", room: ROOM, id: RoomMessageId.make(randomUUID()), text });
const messages = async () =>
  ((await (await ask(`${ROOMS_PATH}/messages?room=${ROOM}&limit=50`)).json()) as RoomPage).messages;
const answer = (url: string, init: RequestInit) =>
  fetch(url, { method: "POST", headers: { "content-type": "application/json" }, ...init });

/** A bot whose webhook accepts at once, and that answers later at the address it was given. */
beforeEach(async () => {
  folder = await fs.mkdtemp(path.join(tmpdir(), "hl-rooms-"));
  received = [];
  records = [];
  opened = [];
  agent = { driverKind: "claudeAgent", auth: "authenticated", asked: [] };
  webhook = Http.createServer((request, response) => {
    let text = "";
    request.on("data", (chunk) => (text += String(chunk)));
    request.on("end", () => {
      if (request.headers.authorization !== `Bearer ${KEY}`) {
        response.writeHead(401).end();
        return;
      }
      const call = JSON.parse(text) as Received;
      received.push(call);
      response.writeHead(200).end("{}");
      if (call.message?.text === "ping") {
        void answer(call.reply.url, { body: JSON.stringify({ text: "**pong**" }) });
      }
    });
  });
  await start();
});
afterEach(async () => {
  await stop();
  await close(webhook);
  await fs.rm(folder, { recursive: true, force: true });
});

const setUp = async () => {
  const url = `http://127.0.0.1:${await listen(webhook)}/hook`;
  expect((await act({ do: "save bot", id: BOT, name: "Grok", url, key: KEY })).status).toBe(200);
  const room = { id: ROOM, name: "Launch", bots: [BOT], checkIn: null };
  expect((await act({ do: "save room", ...room })).status).toBe(200);
};

it("carries a message to a bot and its answer back, and survives a restart", async () => {
  await setUp();
  expect((await say("ping")).status).toBe(200);
  await expect.poll(messages, { timeout: 5000 }).toMatchObject([
    { from: null, text: "ping", calls: [{ bot: BOT, state: "called", problem: null }] },
    { from: BOT, name: "Grok", text: "**pong**" },
  ]);
  const view = await (await ask(ROOMS_PATH)).text();
  expect(JSON.parse(view) as Rooms).toMatchObject({
    bots: [{ hasKey: true, problem: null }],
    rooms: [{ unread: 1, last: { text: "**pong**" } }],
  });
  expect(view).not.toContain(KEY);

  const { pathname } = new URL(received[0]?.reply.url ?? "");
  await stop();
  await start();
  const late = await answer(`http://127.0.0.1:${port}${pathname}`, { body: '{"text":"late"}' });
  expect(late.status).toBe(200);
  expect((await messages()).map(({ text }) => text)).toEqual(["ping", "**pong**", "late"]);
});

it("lets an agent answer with your own sign-in, and says when it can't", async () => {
  await setUp();
  const save = (url: string) => act({ do: "save bot", id: BOT, name: "Claude", url, key: null });
  const last = async () => (await messages()).at(-1);
  await save("agent://claudeAgent/opus");
  await say("hi");
  await expect.poll(last).toMatchObject({ from: BOT, text: "On my own plan" });
  // Not in a project, whose files and instructions are not for the chat.
  expect(agent.asked).toMatchObject([
    {
      cwd: path.join(folder, "group-chats"),
      modelSelection: { instanceId: "claudeAgent", model: "opus" },
    },
  ]);
  expect(opened).toEqual([]);

  const refuses = async (problem: string) => {
    await say("again");
    await expect.poll(last).toMatchObject({ from: null, calls: [{ state: "failed", problem }] });
  };
  agent.auth = "unauthenticated";
  await refuses("Sign in to it in Settings first.");
  agent.auth = "authenticated";
  // This one can use tools while it writes.
  agent.driverKind = "opencode";
  await refuses("This agent was removed or turned off.");
  await save("agent://gone/opus");
  await refuses("This agent was removed or turned off.");
  expect(agent.asked).toHaveLength(1);
});

it("refuses everything else at a bot's address", async () => {
  await setUp();
  await say("hi");
  await expect.poll(() => received.length).toBe(1);
  const url = received[0]?.reply.url ?? "";
  const body = JSON.stringify({ text: "hello" });
  const status = async (to: string, init: RequestInit) => (await answer(to, init)).status;

  expect(await status(`http://127.0.0.1:${port}${BOT_PATH}/${"a".repeat(43)}`, { body })).toBe(404);
  expect(await status(url, { body, headers: { "content-type": "text/plain" } })).toBe(415);
  expect(await status(url, { body: "{" })).toBe(400);
  expect(await status(url, { body: '{"text":1}' })).toBe(400);
  expect(await status(url, { body: JSON.stringify({ text: "x".repeat(8001) }) })).toBe(413);
  const large = JSON.stringify({ text: "x".repeat(200_000) });
  expect(await status(url, { body: large })).toBe(413);
  // Sent in pieces, it says no length.
  const pieces = new Blob([large]).stream();
  expect(await status(url, { body: pieces, duplex: "half" } as RequestInit)).toBe(413);
  // Not the app's page.
  for (const method of ["GET", "HEAD", "PUT", "DELETE"]) {
    expect((await fetch(url, { method })).status).toBe(405);
  }
  expect(await messages()).toHaveLength(1);
});

it("is for the owner only", async () => {
  const body = JSON.stringify({ do: "remove room", id: ROOM });
  for (const [subject, status] of [
    [null, 401],
    ["hyperlattice-guest:abc", 403],
  ] as const) {
    expect((await ask(ROOMS_PATH, {}, subject)).status).toBe(status);
    expect((await ask(`${ROOMS_PATH}/messages?room=${ROOM}`, {}, subject)).status).toBe(status);
    expect((await ask(ROOMS_PATH, { method: "POST", body }, subject)).status).toBe(status);
  }
  const plain = { method: "POST", body, headers: { "content-type": "text/plain" } };
  expect((await ask(ROOMS_PATH, plain)).status).toBe(415);
  expect((await say("hi")).status).toBe(404);
  await setUp();
  expect(await (await say("x".repeat(20_000))).json()).toEqual({
    message: "A message can have up to 8000 characters.",
  });
});

it("keeps keys and a bot's address out of logs and traces", async () => {
  await setUp();
  await say("hi");
  await expect.poll(() => received.length).toBe(1);
  const url = received[0]?.reply.url ?? "";
  await answer(url, { body: '{"text":"hello"}' });
  await answer(url, { body: "{" });
  await fetch(url);
  // One log and one trace for each of these.
  await expect.poll(() => records.filter((line) => line.includes(BOT_PATH)).length).toBe(6);
  expect(records.join("\n")).not.toContain(url.split("/").at(-1));
  expect(records.join("\n")).not.toContain(KEY);
});

it("asks for the public address before every call, always as the same user of it", async () => {
  await setUp();
  await say("hi");
  await expect.poll(() => received.length).toBe(1);
  expect(opened).toHaveLength(0);
  // Not one of the names for this computer, but it leads here, so nothing leaves it.
  const url = `https://127.0.0.2:${(webhook.address() as AddressInfo).port}/hook`;
  await act({ do: "save bot", id: BOT, name: "Grok", url, key: KEY });
  await say("one");
  await say("two");
  // A guest's link may have opened it, and it closes with the last user.
  await expect.poll(() => opened.length).toBe(2);
  expect(new Set(opened).size).toBe(1);
});

it("doesn't keep the app from starting when its file is damaged", async () => {
  await stop();
  await fs.writeFile(path.join(folder, "rooms.db"), "not a database ".repeat(100));
  await start();
  expect(await (await ask("/")).text()).toBe("the app");
  const view = await ask(ROOMS_PATH);
  expect(view.status).toBe(500);
  expect(await view.json()).toEqual({ message: "The group chats could not be read or saved." });
});
