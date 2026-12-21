import { authorName } from "./format";
import type { Author, Thread, ThreadId } from "./protocol";

const COLORS = 6;

/** Gives each thread a color that stays the same while the view is open. */
export class AuthorColors {
  #order: ThreadId[];

  constructor(first: ThreadId) {
    this.#order = [first];
  }

  of(author: Author) {
    if (author.kind === "unknown") return "var(--author-unknown)";
    let index = this.#order.indexOf(author.thread);
    if (index < 0) index = this.#order.push(author.thread) - 1;
    return `var(--author-${(index % COLORS) + 1})`;
  }
}

export function AuthorLabel({
  author,
  colors,
  threads,
}: {
  author: Author;
  colors: AuthorColors;
  threads: ReadonlyMap<ThreadId, Thread>;
}) {
  const name = authorName(author, threads);
  return (
    <span className="author" title={name}>
      <span className="swatch" style={{ background: colors.of(author) }} />
      <span className="author-name">{name}</span>
    </span>
  );
}
