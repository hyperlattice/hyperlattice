/** Reads the files in which the daemon writes down what guests may do. */
// oxlint-disable-next-line effecttsgo/node-builtin-import -- Read on every request, so it must not wait for a fiber.
import * as NodeFS from "node:fs";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- See above.
import * as NodePath from "node:path";

/** Some disks round the time of a change, so two changes close together can look like one. */
const SETTLED_MS = 5000;

/**
 * Reads a file again only after it changed: guests' requests and thread updates ask many times a
 * second. Every call looks at the file first, so that taking something back works at once. Throws
 * if it can't be read.
 */
export function makeRightsReader<T>(name: string, decode: (text: string) => T) {
  const known = new Map<string, { stamp: string; value: T }>();
  return (baseDir: string): T => {
    const file = NodePath.join(baseDir, name);
    const { dev, ino, size, mtimeNs, ctimeNs, mtimeMs } = NodeFS.statSync(file, { bigint: true });
    const stamp = [dev, ino, size, mtimeNs, ctimeNs].join();
    const before = known.get(file);
    if (before?.stamp === stamp) return before.value;
    known.delete(file);
    const value = decode(NodeFS.readFileSync(file, "utf8"));
    if (Date.now() - Number(mtimeMs) > SETTLED_MS) known.set(file, { stamp, value });
    return value;
  };
}
