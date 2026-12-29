import { clip, MAX_BRIEF, oneLine, quote, visibleText } from "./message";

/** What this computer knows about a thread. `null` where it could not be read. */
export type Facts = {
  title: string;
  project: string | null;
  repository: string | null;
  branch: string | null;
  state: string;
  /** Files that are not committed in its folder now. */
  uncommitted: readonly string[] | null;
  /** Files that its finished turns changed, newest first. */
  finished: readonly string[] | null;
  said: {
    /** `null` also in a long thread, where only its end is read. */
    first: string | null;
    /** `null` if that was also the first. */
    last: string | null;
    /** Steps of the agent's list that it has not marked as done. */
    open: readonly string[];
    agent: string | null;
  } | null;
};

/** So that a title or a step can't become a link, code or a picture. */
const plain = (text: string, most: number) =>
  oneLine(visibleText(text), most).replace(/[\\`*[\]<]/g, "\\$&");

/** A prompt or an answer can be huge, and a brief only shows how it starts. */
const START = 10_000;

/** Quoted, so that nothing in it looks like a heading of the brief. */
const block = (text: string, most: number) =>
  quote(clip(visibleText(text.slice(0, START)).replace(/\n{3,}/g, "\n\n"), most));

function list(items: readonly string[], most: number, format: (item: string) => string) {
  const more = items.length - most;
  return [...items.slice(0, most).map(format), ...(more > 0 ? [`and ${more} more`] : [])]
    .map((item) => `- ${item}`)
    .join("\n");
}

const file = (path: string) => `\`${oneLine(path.replaceAll("`", "'"), 120)}\``;

function files(
  paths: readonly string[] | null,
  most: number,
  say: { some: string; none: string; unknown: string },
) {
  if (paths === null) return say.unknown;
  if (paths.length === 0) return say.none;
  return `${say.some}\n\n${list([...new Set(paths)], most, file)}`;
}

function write(facts: Facts, size: number) {
  const { said, repository } = facts;
  const part = (most: number) => Math.max(1, Math.round(most * size));
  const about = [
    `Thread: ${plain(facts.title, 120) || "Untitled"}`,
    facts.project && `Project: ${plain(facts.project, 80)}`,
    // Whoever gets it finds their own copy with this line, so it is never cut.
    repository && repository.length <= 200 && `Repository: ${repository}`,
    facts.branch && `Branch: ${plain(facts.branch, 100)}`,
    `State: ${facts.state}`,
  ];
  const steps = said?.open ?? [];
  return [
    about.filter(Boolean).join("\n"),
    said === null && "The messages of this thread could not be read.",
    said?.first && `## Asked first\n\n${block(said.first, part(500))}`,
    said?.last && `## Asked last\n\n${block(said.last, part(500))}`,
    "## What the files show",
    files(facts.uncommitted, part(15), {
      some: "Not committed in its folder now, which other work may share:",
      none: "Nothing uncommitted in its folder.",
      unknown: "Git could not be read, so uncommitted changes are not known.",
    }),
    files(facts.finished, part(15), {
      some: "Changed in its finished turns:",
      none: "No finished turn changed a file.",
      unknown: "Its checkpoints could not be read, so earlier changes are not known.",
    }),
    (said?.agent || steps.length > 0) && "## What the agent said, not checked",
    steps.length > 0 && `Open in its plan:\n\n${list(steps, part(8), (step) => plain(step, 120))}`,
    said?.agent && block(said.agent, part(700)),
  ]
    .filter(Boolean)
    .join("\n\n");
}

/** Made without an agent. Long parts get shorter until everything fits. */
export function briefOf(facts: Facts) {
  let brief = "";
  for (const size of [1, 0.75, 0.5, 0.3, 0.15]) {
    brief = write(facts, size);
    if (brief.length <= MAX_BRIEF) return brief;
  }
  return clip(brief, MAX_BRIEF);
}
