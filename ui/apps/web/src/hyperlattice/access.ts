import { RemoteEnvironmentAuthorization } from "@t3tools/client-runtime/authorization";
import { environmentEndpointUrl } from "@t3tools/client-runtime/environment";
import { ManagedRelay } from "@t3tools/client-runtime/relay";
import { executeAuthenticatedEnvironmentHttpRequest } from "@t3tools/client-runtime/state/environmentHttpAuth";
import {
  ACTIVITY_PATH,
  type ActivityReport,
  type EnvironmentId,
  LIVE_PATH,
  POOL_PATH,
  type RoomAction,
  ROOMS_PATH,
} from "@t3tools/contracts";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Redacted from "effect/Redacted";
import type { HttpClient } from "effect/http";
import { AtomRegistry } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { readPreparedConnection } from "../state/session";

function run<A, E>(request: Effect.Effect<A, E, HttpClient.HttpClient>, signal?: AbortSignal) {
  return Effect.runPromise(
    AtomRegistry.getResult(appAtomRegistry, connectionAtomRuntime).pipe(
      Effect.flatMap((context) => Effect.provide(request, context)),
    ),
    signal ? { signal } : undefined,
  );
}

function connected(id: EnvironmentId) {
  const prepared = readPreparedConnection(id);
  if (prepared === null) throw new Error("This device is offline.");
  return prepared;
}

const credentials = Effect.gen(function* () {
  return {
    signer: yield* Effect.serviceOption(ManagedRelay.ManagedRelayDpopSigner),
    remoteAuthorization: yield* Effect.serviceOption(
      RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization,
    ),
    requestInit: { redirect: "error" } as const,
    timeoutMs: 12_000,
    group: "auth" as const,
  };
});

/** A fresh ticket for each connection. A proof-bound session signs both the mint and upgrade. */
export async function liveSocketUrl(id: EnvironmentId, signal: AbortSignal) {
  const prepared = connected(id);
  const endpoint = environmentEndpointUrl(prepared.httpBaseUrl, LIVE_PATH);
  const url = new URL(endpoint.replace(/^http/, "ws"));
  if (prepared.httpAuthorization === null) return url.href;
  return run(
    Effect.gen(function* () {
      const auth = yield* credentials;
      const params = { use: "rpc" } as const;
      const { ticket } = yield* executeAuthenticatedEnvironmentHttpRequest({
        ...auth,
        prepared,
        method: "POST",
        url: (urls) => urls.webSocketTicketFor({ params }),
        request: ({ client, headers }) => client.webSocketTicketFor({ headers, params }),
      });
      const token = Redacted.value(ticket);
      url.searchParams.set("wsTicket", token);
      if (prepared.httpAuthorization?._tag === "Dpop") {
        const signer = Option.getOrThrow(auth.signer);
        const proof = yield* signer.createProof({
          method: "GET",
          url: endpoint,
          accessToken: token,
        });
        url.searchParams.set("dpop", proof);
      }
      return url.href;
    }),
    signal,
  );
}

export const poolRequest = (
  id: EnvironmentId,
  path: string,
  body?: unknown,
  signal?: AbortSignal,
) => request(id, POOL_PATH, path, body, signal);

export const activityRequest = (id: EnvironmentId, report: ActivityReport) =>
  request(id, ACTIVITY_PATH, "", report);

export const roomsRequest = (id: EnvironmentId, path: string, action?: RoomAction) =>
  request(id, ROOMS_PATH, path, action);

/** Use the same refreshed credentials and request proofs as the environment's built-in routes. */
async function request(
  id: EnvironmentId,
  base: string,
  path: string,
  body?: unknown,
  signal?: AbortSignal,
) {
  const prepared = connected(id);
  const url = environmentEndpointUrl(prepared.httpBaseUrl, base) + path;
  const method = body === undefined ? "GET" : "POST";
  return run(
    Effect.gen(function* () {
      const auth = yield* credentials;
      return yield* executeAuthenticatedEnvironmentHttpRequest({
        ...auth,
        prepared,
        method,
        url: () => url,
        request: ({ headers }) =>
          Effect.tryPromise((abort) =>
            fetch(url, {
              method,
              headers: {
                ...headers,
                ...(body === undefined ? {} : { "Content-Type": "application/json" }),
              },
              ...(body === undefined ? {} : { body: JSON.stringify(body) }),
              signal: abort,
              credentials: prepared.httpAuthorization === null ? "include" : "omit",
              redirect: "error",
              cache: "no-store",
            }),
          ),
      });
    }),
    signal,
  );
}
