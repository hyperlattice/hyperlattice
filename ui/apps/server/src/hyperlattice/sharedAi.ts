/** Which of this machine's agents each guest may run. They use the owner's subscriptions. */
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import { makeRightsReader } from "./rights.ts";

/** Written by the daemon: provider instance IDs by the ID of a link. */
export const SHARED_AI = "shared-ai.json";

const decode = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Record(Schema.String, Schema.Array(Schema.String))),
);
const read = makeRightsReader(SHARED_AI, (text) => Option.getOrThrow(decode(text)));

/** Nothing, unless the daemon says otherwise. */
export const sharedAi = (baseDir: string, link: string): ReadonlySet<string> => {
  try {
    const lists = read(baseDir);
    return new Set(Object.hasOwn(lists, link) ? lists[link] : []);
  } catch {
    return new Set();
  }
};
