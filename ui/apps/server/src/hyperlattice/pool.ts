/** The only HTTP resources a linked guest can read are explicitly published versions. */
import { homedir } from "node:os";
import {
  AuthAccessWriteScope,
  type AuthClientSession,
  AuthFilesystemReadScope,
  AuthFilesystemWriteScope,
  AuthOrchestrationReadScope,
  AuthSettingsWriteScope,
  POOL_PATH,
  PoolAddInput,
  PoolName,
  PoolOfferInput,
} from "@t3tools/contracts";
import * as ByteSize from "effect/ByteSize";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http";
import * as HttpIncomingMessage from "effect/http/HttpIncomingMessage";

import { type AuthenticatedSession, EnvironmentAuth } from "../auth/EnvironmentAuth.ts";
import { ServerConfig } from "../config.ts";
import { PoolFailure } from "./poolFiles.ts";
import { makePool } from "./poolStore.ts";
import { isGuest } from "./subjects.ts";

const MAX_REQUEST_BYTES = 3 * 1024 * 1024; // Base64 plus the file names and envelope.
const json = (status: number, body: unknown) =>
  HttpServerResponse.jsonUnsafe(body, { status, headers: { "cache-control": "no-store" } });

const failure = (error: unknown) =>
  error instanceof PoolFailure
    ? error
    : new PoolFailure("Cannot access the pool on this device.", 500);

type Route = "mine" | "offered" | "skill" | "offer" | "add";

export function poolAccess(
  route: Route,
  session: AuthenticatedSession,
  active: readonly Pick<AuthClientSession, "sessionId" | "subject" | "scopes">[],
) {
  if (isGuest(session.subject)) {
    if (route !== "offered" && route !== "skill") return null;
    // HTTP authentication intentionally strips guest permissions. Check the original grant for
    // this still-active session without restoring any other scopes to the HTTP request.
    return active.some(
      (grant) =>
        grant.sessionId === session.sessionId &&
        grant.subject === session.subject &&
        grant.scopes.includes(AuthOrchestrationReadScope),
    )
      ? "guest"
      : null;
  }
  return [
    AuthAccessWriteScope,
    AuthSettingsWriteScope,
    AuthFilesystemReadScope,
    AuthFilesystemWriteScope,
  ].every((scope) => session.scopes.includes(scope))
    ? "owner"
    : null;
}

const isName = Schema.is(PoolName);
const decodeAdd = Schema.decodeUnknownEffect(PoolAddInput);
const decodeOffer = Schema.decodeUnknownEffect(PoolOfferInput);

export const poolRouteLayer = Layer.unwrap(
  Effect.gen(function* () {
    const auth = yield* EnvironmentAuth;
    const { baseDir } = yield* ServerConfig;
    const pool = makePool(homedir(), baseDir);
    const writes = yield* Semaphore.make(1);
    const reads = yield* Semaphore.make(3);

    function handle(route: Route) {
      return Effect.gen(function* () {
        const request = yield* HttpServerRequest.HttpServerRequest;
        const session = yield* auth.authenticateHttpRequest(request).pipe(Effect.option);
        if (session._tag === "None") return json(401, { message: "Sign in to use this pool." });
        const active = isGuest(session.value.subject)
          ? yield* auth.listSessions().pipe(Effect.orElseSucceed(() => []))
          : [];
        const access = poolAccess(route, session.value, active);
        if (!access) {
          return json(403, { message: "This pool action is not shared with you." });
        }
        const read = (operation: () => Promise<unknown>) =>
          Effect.tryPromise({ try: operation, catch: failure }).pipe(reads.withPermits(1));
        const write = (operation: () => Promise<unknown>) =>
          Effect.tryPromise({ try: operation, catch: failure }).pipe(
            Effect.uninterruptible,
            writes.withPermits(1),
          );
        if (route === "mine") return json(200, yield* read(pool.mine));
        if (route === "offered") return json(200, yield* read(pool.offered));
        if (route === "skill") {
          const name = new URLSearchParams(request.url.split("?", 2)[1]).get("name");
          if (!isName(name)) return json(400, { message: "Invalid skill name." });
          return json(200, yield* read(() => pool.skill(name, access === "owner")));
        }

        if (
          request.headers["content-type"]?.split(";")[0]?.trim().toLowerCase() !==
          "application/json"
        ) {
          return json(415, { message: "The pool accepts JSON only." });
        }
        if (Number(request.headers["content-length"] ?? "0") > MAX_REQUEST_BYTES) {
          return json(413, { message: "This request is too large." });
        }
        const invalid = () => new PoolFailure("Invalid pool request.");
        const body = yield* request.json.pipe(
          Effect.provideService(HttpIncomingMessage.MaxBodySize, ByteSize.bytes(MAX_REQUEST_BYTES)),
          Effect.mapError(invalid),
        );
        if (route === "offer") {
          const input = yield* decodeOffer(body).pipe(Effect.mapError(invalid));
          return json(200, yield* write(() => pool.offer(input)));
        }
        const input = yield* decodeAdd(body).pipe(Effect.mapError(invalid));
        return json(200, yield* write(() => pool.add(input)));
      }).pipe(
        Effect.catch((error) => Effect.succeed(json(error.status, { message: error.message }))),
      );
    }

    return Layer.mergeAll(
      HttpRouter.add("GET", POOL_PATH, handle("offered")),
      HttpRouter.add("GET", `${POOL_PATH}/mine`, handle("mine")),
      HttpRouter.add("GET", `${POOL_PATH}/skill`, handle("skill")),
      HttpRouter.add("POST", `${POOL_PATH}/offer`, handle("offer")),
      HttpRouter.add("POST", `${POOL_PATH}/add`, handle("add")),
    );
  }),
);
