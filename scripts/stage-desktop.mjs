// Stage the already-built UI and the host platform's runtime without pnpm junctions.
import { copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { basename, join, relative, resolve, sep } from "node:path";
import { selectCliRuntimeExternalDependencies } from "../ui/scripts/lib/cli-external-packages.ts";

const server = resolve(import.meta.dirname, "../ui/apps/server");
const out = resolve(import.meta.dirname, "../target/desktop-runtime");
const manifest = (dir) => JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
const node = process.platform === "win32" ? "node.exe" : "node";
const license = process.argv[2];
if (!license || !readFileSync(license, "utf8").includes("Node.js")) {
  throw new Error("Pass the LICENSE file for the Node.js release being bundled.");
}
for (const file of ["dist/bin.mjs", "dist/client/index.html"]) {
  if (!existsSync(join(server, file))) throw new Error(`Build the UI first. Missing ${file}`);
}
rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });
copyFileSync(process.execPath, join(out, node));
copyFileSync(license, join(out, "LICENSE-node.txt"));
cpSync(join(server, "dist"), join(out, "dist"), { recursive: true });

// Resolve from each package's real location, just as Node does under pnpm.
// Hoist shared dependencies to keep installed paths short on Windows.
const installed = new Map();
function supports(list, platform) {
  if (!list) return true;
  return !list.includes("!" + platform) &&
    (list.every((item) => item.startsWith("!")) || list.includes(platform));
}

function include(parent, destination, name, optional = false) {
  const paths = createRequire(join(parent, "package.json")).resolve.paths(name);
  const found = paths.map((dir) => join(dir, name)).find((dir) => existsSync(join(dir, "package.json")));
  if (!found && optional) return;
  if (!found) throw new Error(`Missing runtime package ${name} for ${parent}`);
  const source = realpathSync(found);
  const pkg = manifest(source);
  if (optional && (!supports(pkg.os, process.platform) || !supports(pkg.cpu, process.arch))) return;
  const root = join(out, "node_modules", name);
  const target = installed.has(root) && installed.get(root) !== source
    ? join(destination, "node_modules", name)
    : root;
  if (installed.get(target) === source) return;
  installed.set(target, source);
  cpSync(source, target, {
    recursive: true,
    dereference: true,
    filter(path) {
      if (basename(path) === "node_modules") return false;
      // The ONNX tarball contains native libraries for all hosts.
      if (name !== "onnxruntime-node") return true;
      const [bin, abi, os, arch] = relative(source, path).split(sep);
      if (bin !== "bin" || !abi?.startsWith("napi-")) return true;
      return (!os || os === process.platform) && (!arch || arch === process.arch);
    },
  });
  for (const dep of Object.keys({ ...pkg.dependencies, ...pkg.optionalDependencies, ...pkg.peerDependencies })) {
    include(source, target, dep, !!(pkg.optionalDependencies?.[dep] || pkg.peerDependenciesMeta?.[dep]?.optional));
  }
}
for (const name of Object.keys(selectCliRuntimeExternalDependencies(manifest(server).dependencies))) {
  include(server, out, name);
}
console.log(`Staged Node ${process.version}, the UI and ${installed.size} runtime packages in ${out}`);
