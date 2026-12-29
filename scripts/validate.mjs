// Keep the disk-heavy validation steps sequential. A locked target is a failed step.
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const ui = fileURLToPath(new URL("../ui/", import.meta.url));
const steps = [
  [root, process.execPath, "scripts/check.mjs"],
  [root, "cargo", "fmt", "--all"],
  [root, "cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
  [root, "cargo", "test", "--workspace", "--no-fail-fast"],
];
if (process.argv.includes("--ui")) {
  for (const script of ["typecheck", "build"]) {
    const args = ["npx", "--yes", "pnpm@12.26.0", "run", script];
    steps.push(process.platform === "win32" ? [ui, "cmd.exe", "/d", "/c", ...args] : [ui, ...args]);
  }
}
for (const [cwd, command, ...args] of steps) {
  console.log([command, ...args].join(" "));
  const result = spawnSync(command, args, { cwd, stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}
