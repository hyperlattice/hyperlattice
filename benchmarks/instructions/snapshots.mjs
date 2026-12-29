// Build immutable input objects. No checkout, branch, user index or workspace file is changed.
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const plan = JSON.parse(readFileSync(new URL("design.json", import.meta.url), "utf8"));
const dir = mkdtempSync(join(tmpdir(), "hl-eval-"));
const git = (args, input) => execFileSync("git", args, {
  cwd: fileURLToPath(new URL("../../", import.meta.url)),
  env: { ...process.env, GIT_INDEX_FILE: join(dir, "index"),
    GIT_AUTHOR_DATE: "2026-12-29T00:00:00Z", GIT_COMMITTER_DATE: "2026-12-29T00:00:00Z",
    GIT_AUTHOR_NAME: "Evaluation", GIT_COMMITTER_NAME: "Evaluation",
    GIT_AUTHOR_EMAIL: "eval@example.invalid", GIT_COMMITTER_EMAIL: "eval@example.invalid" },
  input, encoding: "utf8",
}).trim();

try {
  const files = git(["ls-tree", "-r", "--name-only", plan.source])
    .split("\n").filter((file) => /\.(md|mdx|mdc)$/i.test(file));
  for (const variant of ["A", "B", "C"]) {
    git(["read-tree", plan.source]);
    if (variant !== "A") {
      const remove = files.filter((file) => file !== "AGENTS.md" &&
        !(variant === "B" && (file === "README.md" || file.startsWith("docs/"))));
      git(["update-index", "--force-remove", "--", ...remove]);
      const notes = plan.commonRoot + (variant === "B"
        ? git(["show", plan.source + ":AGENTS.md"]).split("\n").find((line) => line.startsWith("`ui/`")) + "\n"
        : "");
      const blob = git(["hash-object", "-w", "--stdin"], notes);
      git(["update-index", "--add", "--cacheinfo", "100644", blob, "AGENTS.md"]);
    }
    const commit = git(["commit-tree", git(["write-tree"]), "-m", "Task input"]);
    const changed = git(["diff", "--name-only", plan.source, commit]);
    if (changed && changed.split("\n").some((file) => !files.includes(file))) throw Error(changed);
    console.log(variant, commit);
  }
} finally {
  rmSync(dir, { recursive: true, force: true });
}
