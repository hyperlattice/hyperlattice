/** Takes the owner's report of what linked people are doing. Nobody can read it back over HTTP. */
import { ACTIVITY_PATH, ActivityReport, AuthAccessWriteScope } from "@t3tools/contracts";
import * as ByteSize from "effect/ByteSize";
import * as Clock from "effect/Clock";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http";
import * as HttpIncomingMessage from "effect/http/HttpIncomingMessage";

import { type AuthenticatedSession, EnvironmentAuth } from "../auth/EnvironmentAuth.ts";
import { PeopleActivity } from "./activityStore.ts";
import { isGuest } from "./subjects.ts";

const MAX_REQUEST_BYTES = 1024 * 1024;
const json = (status: number, body: unknown) =>
  HttpServerResponse.jsonUnsafe(body, { status, headers: { "cache-control": "no-store" } });
const decode = Schema.decodeUnknownEffect(ActivityReport);

/** Agents read these reports, so only the owner may write them. */
export const mayReport = (session: Pick<AuthenticatedSession, "subject" | "scopes">) =>
  !isGuest(session.subject) && session.scopes.includes(AuthAccessWriteScope);

export const receiveActivity = Effect.gen(function* () {
  const auth = yield* EnvironmentAuth;
  const request = yield* HttpServerRequest.HttpServerRequest;
  const session = yield* auth.authenticateHttpRequest(request).pipe(Effect.option);
  if (session._tag === "None") return json(401, { message: "Sign in to report activity." });
  if (!mayReport(session.value)) {
    return json(403, { message: "Only the owner of this device can report activity." });
  }
  if (request.headers["content-type"]?.split(";")[0]?.trim().toLowerCase() !== "application/json") {
    return json(415, { message: "Activity is JSON only." });
  }
  if (Number(request.headers["content-length"] ?? "0") > MAX_REQUEST_BYTES) {
    return json(413, { message: "This request is too large." });
  }
  const report = yield* request.json.pipe(
    Effect.provideService(HttpIncomingMessage.MaxBodySize, ByteSize.bytes(MAX_REQUEST_BYTES)),
    Effect.flatMap(decode),
    Effect.option,
  );
  if (report._tag === "None") return json(400, { message: "Invalid activity report." });
  (yield* PeopleActivity).receive(report.value, yield* Clock.currentTimeMillis);
  return json(200, {});
});

export const activityRouteLayer = HttpRouter.add("POST", ACTIVITY_PATH, receiveActivity);
