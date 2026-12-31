import * as Schema from "effect/Schema";

import { readLocalStorageValue } from "../../../hooks/useLocalStorage";

export const key = "hyperlattice:inbox:later:v1";
export const schema = Schema.Record(Schema.String, Schema.String);
export const empty: Readonly<Record<string, string>> = {};

export function readLater() {
  return readLocalStorageValue(key, empty, schema);
}
