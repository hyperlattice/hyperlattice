import * as NodeHttpServerRequest from "@effect/platform-node/NodeHttpServerRequest";
import {
  AuthAccessWriteScope,
  AuthOrchestrationOperateScope,
  AuthOrchestrationReadScope,
  LIVE_PATH,
  type LiveServerMessage,
} from "@t3tools/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Schedule from "effect/Schedule";
import * as Stream from "effect/Stream";
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http";
import type * as Socket from "effect/socket/Socket";
import { EnvironmentAuth } from "../auth/EnvironmentAuth.ts";
import { SessionStore } from "../auth/SessionStore.ts";
import { ServerConfig } from "../config.ts";
import { ThreadManagementService } from "../orchestration-v2/ThreadManagementService.ts";
import { makeLiveRoom } from "./liveRoom.ts";
import { audience, familyOf, SHARING } from "./sharing.ts";
import { guestLink } from "./subjects.ts";

/** Each client drains its own queue. Drop a stalled connection rather than stall the room. */
const serve = Effect.fnUntraced(function* (
  socket: Socket.Socket,
  room: ReturnType<typeof makeLiveRoom>,
  guest: { readonly name: string; readonly link: string } | null,
  stalled: () => boolean,
) {
  const reader = yield* socket.reader;
  const writer = yield* socket.writer;
  const out = yield* Queue.dropping<LiveServerMessage>(128);
  const done = yield* Deferred.make<void>();
  const stop = () => {
    Deferred.doneUnsafe(done, Effect.void);
  };
  const client = room.connect(
    guest,
    (message) => {
      if (!Queue.offerUnsafe(out, message)) stop();
    },
    stop,
    Date.now(),
  );
  yield* Effect.addFinalizer(() => Effect.sync(client.close));

  const read = Effect.gen(function* () {
    while (!Deferred.isDoneUnsafe(done)) {
      for (const frame of yield* reader.pull) {
        if (Deferred.isDoneUnsafe(done)) return;
        yield* client.receive(frame, Date.now());
      }
    }
  });
  const write = Effect.gen(function* () {
    while (true) {
      const message = yield* Queue.take(out);
      if (Deferred.isDoneUnsafe(done) || stalled()) return;
      yield* writer.write(JSON.stringify(message));
    }
  });
  yield* Effect.raceAllFirst([read, write, Deferred.await(done)]);
});

export const liveRouteLayer = Layer.unwrap(
  Effect.gen(function* () {
    const auth = yield* EnvironmentAuth;
    const sessions = yield* SessionStore;
    const threads = yield* ThreadManagementService;
    const { baseDir } = yield* ServerConfig;
    const fs = yield* FileSystem.FileSystem;
    const room = makeLiveRoom(
      (thread) =>
        threads.getThreadShell(thread).pipe(
          Effect.orElseSucceed(() => null),
          Effect.flatMap((shell) =>
            shell === null ? Effect.succeed(null) : familyOf(threads, shell),
          ),
        ),
      (family) => audience(baseDir, family),
    );

    // A thread may move out of a shared project. Invalidate the lookup on a move
    // or deletion so the high-frequency events need no database or filesystem I/O.
    yield* threads.streamDomainEvents.pipe(
      Stream.runForEach((event) =>
        Effect.sync(() => {
          if (event.type === "thread.deleted") room.threadChanged(event.threadId, null);
          if (event.type === "thread.metadata-updated") {
            room.threadChanged(event.threadId, event.payload.projectId);
          }
        }),
      ),
      Effect.onError(() => Effect.sync(room.closeAll)),
      Effect.retry(Schedule.spaced("1 second")),
      Effect.forkScoped,
    );
    yield* fs.watch(baseDir).pipe(
      Stream.filter((event) => event.path.endsWith(SHARING)),
      Stream.runForEach(() => Effect.sync(room.refreshSharing)),
      Effect.ignore,
      Effect.forkScoped,
    );
    // The daemon also hangs up guest links on changes. Read periodically as a
    // fallback for missed filesystem notifications, even when all viewers are idle.
    yield* Effect.forever(
      Effect.sleep("1 second").pipe(
        Effect.andThen(
          Effect.sync(() => {
            room.refreshSharing();
            room.tick(Date.now());
          }),
        ),
      ),
    ).pipe(Effect.forkScoped);

    return HttpRouter.add(
      "GET",
      LIVE_PATH,
      Effect.gen(function* () {
        const request = yield* HttpServerRequest.HttpServerRequest;
        // Like /ws, this accepts a proof-bound RPC ticket or a local browser session.
        const result = yield* auth.authenticateWebSocketUpgrade(request, "rpc").pipe(Effect.result);
        if (result._tag === "Failure") return HttpServerResponse.empty({ status: 401 });
        const { scopes, sessionId, subject, proofKeyThumbprint } = result.success;
        const link = guestLink(subject);
        if (
          !scopes.includes(AuthOrchestrationReadScope) ||
          !scopes.includes(AuthOrchestrationOperateScope) ||
          (link === null && !scopes.includes(AuthAccessWriteScope))
        )
          return HttpServerResponse.empty({ status: 403 });

        let guest: { name: string; link: string } | null = null;
        if (link !== null) {
          // The daemon sets this session's label to “person · device” at pairing.
          const active = yield* sessions.listActive().pipe(Effect.orElseSucceed(() => []));
          const row = active.find(
            (item) => item.sessionId === sessionId && item.subject === subject,
          );
          if (!row) return HttpServerResponse.empty({ status: 403 });
          guest = { name: row.client.label?.split(" · ")[0]?.trim() || "Guest", link };
        }
        const transport = NodeHttpServerRequest.toIncomingMessage(request).socket;
        const socket = yield* request.upgrade;
        yield* Effect.raceFirst(
          serve(socket, room, guest, () => transport.writableLength > 256 * 1024),
          sessions.awaitInvalidation(sessionId, proofKeyThumbprint),
        ).pipe(Effect.scoped, Effect.ignore);
        return HttpServerResponse.empty();
      }),
    );
  }),
);
