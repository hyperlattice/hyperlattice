// A read-only check before downloading dependencies or starting the desktop build.
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, realpathSync } from "node:fs";
import { isAbsolute, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const ui = realpathSync(join(root, "ui"));
const read = (file) => readFileSync(file, "utf8");
const node = JSON.parse(read(join(ui, "package.json"))).engines.node.slice(2);
const rust = /^rust-version = "([^"]+)"/m.exec(read(join(root, "Cargo.toml")))[1];

function check(name, version, minimum, fix) {
  if (version) {
    const [major, minor] = version.split(".").map(Number);
    const [wantMajor, wantMinor] = (minimum ?? "0.0").split(".").map(Number);
    if (major > wantMajor || (major === wantMajor && minor >= wantMinor)) {
      console.log(`OK    ${name} ${version}`);
      return;
    }
  }
  process.exitCode = 1;
  console.error(`FIX   ${name} ${version || "unavailable"}. ${fix}`);
}

function version(command) {
  // npx is a .cmd shim on Windows. Only run fixed tool names.
  const shim = process.platform === "win32" && command === "npx";
  const args = shim ? ["/d", "/c", "npx --version"] : ["--version"];
  const result = spawnSync(shim ? "cmd.exe" : command, args, {
    cwd: root,
    timeout: 30000,
    encoding: "utf8",
  });
  if (result.error?.code === "ETIMEDOUT") {
    console.error(`      ${command} took over 30 seconds. Retry when the machine is less busy.`);
  }
  return result.status === 0 && result.stdout.match(/\d+\.\d+(?:\.\d+)?/)?.[0];
}

check("Node.js", process.versions.node, node, `Install Node.js ${node} or newer.`);
check("npx", version("npx"), null, "Install npm with Node.js and put npx on PATH.");
check("Git", version("git"), null, "Install Git and put git on PATH.");
for (const tool of ["rustc", "cargo"]) {
  check(tool, version(tool), rust, `Install Rust ${rust} or newer using rustup.`);
}

// A copied node_modules can still resolve imports, but to a different version of the code.
for (const app of ["web", "server"]) {
  const folder = join(ui, "apps", app);
  const modules = join(folder, "node_modules");
  if (!existsSync(modules)) {
    console.log(`NEXT  Install the UI packages for ${app} as shown in README.md.`);
    continue;
  }
  const manifest = JSON.parse(read(join(folder, "package.json")));
  const dependencies = { ...manifest.dependencies, ...manifest.devDependencies };
  const failures = [];
  for (const [name, spec] of Object.entries(dependencies)) {
    if (!spec.startsWith("workspace:")) continue;
    const path = join(modules, name);
    const target = existsSync(path) && realpathSync(path);
    const location = target && relative(ui, target);
    if (!target || isAbsolute(location) || /^\.\.(?:[\\/]|$)/.test(location)) {
      failures.push(`${name} → ${target || "missing"}`);
    }
  }
  if (failures.length) {
    process.exitCode = 1;
    console.error(`FIX   ${app} has ${failures.length} missing or external workspace links. ${failures[0]}`);
    console.error("      Run npx --yes pnpm@12.26.0 install --frozen-lockfile in this checkout's ui folder.");
  } else {
    console.log(`OK    ${app} workspace links`);
  }
}
