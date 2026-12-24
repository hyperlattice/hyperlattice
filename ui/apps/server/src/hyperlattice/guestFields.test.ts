import * as fs from "node:fs";
import {
  ORCHESTRATION_V2_WS_METHODS,
  OrchestrationV2Command,
  OrchestrationV2ThreadLaunchInput,
  WsRpcGroup,
} from "@t3tools/contracts";
import type * as SchemaAST from "effect/SchemaAST";
import { expect, it } from "vite-plus/test";

import { ALLOWED } from "./guest.ts";
import reviewed from "./guestFields.json" with { type: "json" };

/** The names in it, and in what those hold: enough to see that a request can ask for more. */
const fieldsOf = (ast: SchemaAST.AST, depth = 2): string[] => {
  switch (ast._tag) {
    case "Objects":
      return ast.propertySignatures.flatMap(({ name, type }) => [
        String(name),
        ...(depth > 1 ? fieldsOf(type, depth - 1).map((inner) => `${String(name)}.${inner}`) : []),
      ]);
    case "Union":
      return ast.types.flatMap((type) => fieldsOf(type, depth));
    case "Arrays":
      return [...ast.elements, ...ast.rest].flatMap((type) => fieldsOf(type, depth));
    case "Suspend":
      return fieldsOf(ast.thunk(), depth);
    default:
      return [];
  }
};
const sorted = (ast: SchemaAST.AST) => [...new Set(fieldsOf(ast))].sort();

it("has been read again for every field that a guest can send", () => {
  const source = fs.readFileSync(new URL("./guest.ts", import.meta.url), "utf8");
  const now: Record<string, string[]> = {};
  for (const method of Object.keys(ALLOWED)) {
    // Its commands are listed one by one below.
    if (method === ORCHESTRATION_V2_WS_METHODS.dispatchCommand) continue;
    const request = [...WsRpcGroup.requests.values()].find(({ _tag }) => _tag === method);
    if (request === undefined) throw new Error(`${method} is no request any more.`);
    now[method] = sorted(request.payloadSchema.ast);
  }
  for (const member of OrchestrationV2Command.members) {
    const type = member.fields.type.literal;
    if (source.includes(`case "${type}":`)) now[type] = sorted(member.ast);
  }
  now["launch"] = sorted(OrchestrationV2ThreadLaunchInput.ast);
  expect(
    now,
    "Guests can send new fields. Decide about each in guest.ts, then add it to guestFields.json.",
  ).toEqual(reviewed);
});
