/** Group chats with the owner's bots: requests of the owner's app, and what bots send back. */
import { chmodSync } from "node:fs";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import {
  AuthAccessWriteScope,
  AuthSettingsWriteScope,
  BOT_PATH,
  isProviderAvailable,
  ProviderInstanceId,
  RoomAction,
  type RoomAgent,
  roomAgentDrivers,
  RoomId,
  ROOMS_PATH,
} from "@t3tools/contracts";
import * as ByteSize from "effect/ByteSize";
import * as Effect from "effect/Effect";
import * as FiberSet from "effect/FiberSet";
import * as Layer from "effect/Layer";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http";
import * as HttpIncomingMessage from "effect/http/HttpIncomingMessage";

import { type AuthenticatedSession, EnvironmentAuth } from "../auth/EnvironmentAuth.ts";
import { ServerConfig } from "../config.ts";
import { ProviderInstanceRegistry } from "../provider/ProviderInstanceRegistry.ts";
import { QuickTunnel } from "./quickTunnel.ts";
import { makeRooms, RoomFailure } from "./roomStore.ts";
import { isGuest } from "./subjects.ts";

const MAX_REQUEST_BYTES = 128 * 1024;
/** Below the app's own limit for a request. */
const LONG_WAIT = 9_000;

const json = (status: number, body: unknown) =>
  HttpServerResponse.jsonUnsafe(body, { status, headers: { "cache-control": "no-store" } });
const failure = (error: unknown) =>
  error instanceof RoomFailure
    ? error
    : new RoomFailure("The group chats could not be read or saved.", 500);

/** Bots see what is written here and act on it, so nobody else may read or write it. */
export const mayUseRooms = (session: Pick<AuthenticatedSession, "subject" | "scopes">) =>
  !isGuest(session.subject) &&
  [AuthAccessWriteScope, AuthSettingsWriteScope].every((scope) => session.scopes.includes(scope));

const decodeAction = Schema.decodeUnknownEffect(RoomAction);
const decodeAnswer = Schema.decodeUnknownEffect(Schema.Struct({ text: Schema.String }));
const isRoomId = Schema.is(RoomId);

const readJson = (request: HttpServerRequest.HttpServerRequest) =>
  Effect.gen(function* () {
    const type = request.headers["content-type"]?.split(";")[0]?.trim().toLowerCase();
    if (type !== "application/json") {
      return yield* Effect.fail(new RoomFailure("Send JSON, with its content type.", 415));
    }
    if (Number(request.headers["content-length"] ?? "0") > MAX_REQUEST_BYTES) {
      return yield* Effect.fail(new RoomFailure("This request is too large.", 413));
    }
    return yield* request.json.pipe(
      Effect.provideService(HttpIncomingMessage.MaxBodySize, ByteSize.bytes(MAX_REQUEST_BYTES)),
      Effect.mapError(({ reason }) =>
        reason._tag === "RequestParseError" && reason.reason === "BodyTooLarge"
          ? new RoomFailure("This request is too large.", 413)
          : new RoomFailure("This is not valid JSON."),
      ),
    );
  });

const answered = Effect.catch((error: RoomFailure) =>
  Effect.succeed(json(error.status, { message: error.message })),
);

export const roomRouteLayer = Layer.unwrap(
  Effect.gen(function* () {
    const auth = yield* EnvironmentAuth;
    const tunnel = yield* QuickTunnel;
    const { port, stateDir } = yield* ServerConfig;
    const agents = yield* ProviderInstanceRegistry;
    // Ends the agents that still write when the server closes.
    const running = yield* FiberSet.makeRuntimePromise();

    /**
     * One answer of an agent, on its own sign-in. It never goes to another agent, unlike other
     * short texts, since this one takes part under its name.
     */
    const write = Effect.fn("rooms.write")(function* ({ instanceId, model }: RoomAgent, prompt) {
      const id = ProviderInstanceId.make(instanceId);
      const agent = yield* agents.getInstance(id);
      if (!agent || !agent.enabled || !roomAgentDrivers.includes(agent.driverKind)) {
        return yield* Effect.fail(new RoomFailure("This agent was removed or turned off."));
      }
      const { auth, installed, status, ...snapshot } = yield* agent.snapshot.getSnapshot;
      if (!isProviderAvailable({ auth, installed, status, ...snapshot })) {
        return yield* Effect.fail(new RoomFailure("This agent can't run on this computer."));
      }
      if (auth.status === "unauthenticated") {
        return yield* Effect.fail(new RoomFailure("Sign in to it in Settings first."));
      }
      // Without a project's files and instructions.
      const cwd = join(stateDir, "group-chats");
      yield* Effect.promise(() => mkdir(cwd, { recursive: true }));
      const { transcription } = yield* agent.textGeneration.generateTranscriptionPostProcessing({
        cwd,
        prompt,
        modelSelection: { instanceId: id, model },
      });
      return transcription;
    });

    const file = join(stateDir, "rooms.db");
    let opened: ReturnType<typeof makeRooms> | null = null;
    /** Opened when needed, so that a damaged file does not keep the whole app from starting. */
    const rooms = () => {
      if (opened) return opened;
      opened = makeRooms({
        file,
        // Asked for before every call: the tunnel may be there for a guest only, and close with it.
        address: async (local) =>
          local
            ? `http://127.0.0.1:${port}`
            : `https://${await Effect.runPromise(tunnel.open(needed))}`,
        write: (agent, prompt) =>
          running(
            write(agent, prompt).pipe(
              Effect.catchTag("TextGenerationError", ({ detail }) =>
                Effect.fail(new RoomFailure(`It could not answer. ${detail.slice(0, 300)}`)),
              ),
            ),
          ),
      });
      // It holds the bots' keys.
      chmodSync(file, 0o600);
      return opened;
    };
    const needed = Effect.try(() => rooms().expectsAnswers()).pipe(
      Effect.orElseSucceed(() => false),
    );
    yield* Effect.addFinalizer(() => Effect.sync(() => opened?.close()));
    yield* Effect.try({ try: () => rooms().checkIn(), catch: failure }).pipe(
      Effect.catch((error) => Effect.logWarning("Bots could not be asked.", { error })),
      Effect.repeat(Schedule.spaced("1 minute")),
      Effect.forkScoped,
    );

    const attempt = <T>(work: () => T | Promise<T>) =>
      Effect.tryPromise({ try: async () => work(), catch: failure });

    const own = (
      handle: (
        request: HttpServerRequest.HttpServerRequest,
        query: URLSearchParams,
      ) => Effect.Effect<unknown, RoomFailure>,
    ) =>
      Effect.gen(function* () {
        const request = yield* HttpServerRequest.HttpServerRequest;
        const session = yield* auth.authenticateHttpRequest(request).pipe(Effect.option);
        if (session._tag === "None") return json(401, { message: "Sign in to use group chats." });
        if (!mayUseRooms(session.value)) {
          return json(403, { message: "Only the owner of this device can use its group chats." });
        }
        const query = new URLSearchParams(request.url.split("?", 2)[1]);
        return json(200, yield* handle(request, query));
      }).pipe(answered);

    return Layer.mergeAll(
      HttpRouter.add(
        "GET",
        ROOMS_PATH,
        own((_, query) => {
          const seen = query.get("seen");
          return attempt(() => rooms().wait(seen === null ? null : Number(seen), LONG_WAIT));
        }),
      ),
      HttpRouter.add(
        "GET",
        `${ROOMS_PATH}/messages`,
        own((_, query) => {
          const room = query.get("room");
          return isRoomId(room)
            ? attempt(() => rooms().page(room, Number(query.get("limit"))))
            : Effect.fail(new RoomFailure("Which group chat?"));
        }),
      ),
      HttpRouter.add(
        "POST",
        ROOMS_PATH,
        own((request) =>
          readJson(request).pipe(
            Effect.flatMap((body) =>
              decodeAction(body).pipe(
                Effect.mapError(
                  () => new RoomFailure("Check the name: up to 40 characters, without @."),
                ),
              ),
            ),
            Effect.flatMap((action) => attempt(() => rooms().act(action))),
            Effect.as({}),
          ),
        ),
      ),
      HttpRouter.add(
        "*",
        `${BOT_PATH}/:token`,
        Effect.gen(function* () {
          const request = yield* HttpServerRequest.HttpServerRequest;
          if (request.method !== "POST") {
            return yield* Effect.fail(new RoomFailure("Send a POST request.", 405));
          }
          const { token = "" } = yield* HttpRouter.params;
          const { text } = yield* readJson(request).pipe(
            Effect.flatMap((body) =>
              decodeAnswer(body).pipe(
                Effect.mapError(() => new RoomFailure('Send {"text": "what you want to say"}.')),
              ),
            ),
          );
          yield* attempt(() => rooms().answer(token, text));
          return json(200, { ok: true });
        }).pipe(answered),
        // Keeps it out of traces and logs. Without the other methods, this would only cover POST.
        { redactedParams: ["token"] },
      ),
    );
  }),
);
