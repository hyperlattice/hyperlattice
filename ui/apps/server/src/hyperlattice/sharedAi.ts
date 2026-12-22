/** Which of this machine's agents each guest may run. They use the owner's subscriptions. */
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Read on every request, so it must not wait for a fiber.
import * as NodeFS from "node:fs";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- See above.
import * as NodePath from "node:path";

/** Written by the daemon: provider instance IDs by the ID of a link. */
export const SHARED_AI = "shared-ai.json";

const decode = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Record(Schema.String, Schema.Array(Schema.String))),
);

/** Nothing, unless the daemon says otherwise. */
export const sharedAi = (baseDir: string, link: string): ReadonlySet<string> => {
  try {
    const lists = Option.getOrThrow(
      decode(NodeFS.readFileSync(NodePath.join(baseDir, SHARED_AI), "utf8")),
    );
    return new Set(Object.hasOwn(lists, link) ? lists[link] : []);
  } catch {
    return new Set();
  }
};
