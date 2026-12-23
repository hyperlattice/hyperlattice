import { resolveUserMessageGrouping } from "@t3tools/client-runtime/user-message";
import { expect, it } from "vite-plus/test";

const from = (name?: string) => ({
  role: "user",
  text: "Hello",
  ...(name && { context: { sender: { name } } }),
});

it("keeps the messages of different people apart", () => {
  const group = (a: string | undefined, b: string | undefined, c: string | undefined) => {
    const { groupedWithPrevious, groupedWithNext } = resolveUserMessageGrouping(
      from(b),
      from(a),
      from(c),
    );
    return [groupedWithPrevious, groupedWithNext];
  };
  expect(group("Ada", "Ada", "Ada")).toEqual([true, true]);
  expect(group(undefined, "Ada", undefined)).toEqual([false, false]);
  expect(group("Ada", undefined, undefined)).toEqual([false, true]);
  expect(group("Ada", "Sam", "Sam")).toEqual([false, true]);
});
