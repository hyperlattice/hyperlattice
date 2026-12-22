import { LanguageDescription, syntaxHighlighting } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { getChunks, unifiedMergeView } from "@codemirror/merge";
import { Compartment, EditorState } from "@codemirror/state";
import {
  drawSelection,
  EditorView,
  GutterMarker,
  gutter,
  highlightSpecialChars,
  lineNumbers,
} from "@codemirror/view";
import { classHighlighter } from "@lezer/highlight";
import { useEffect, useRef } from "react";
import type { AuthorColors } from "./authors";
import { authorName } from "./format";
import type { Revision, Thread, ThreadId } from "./protocol";

class AuthorMarker extends GutterMarker {
  constructor(
    readonly color: string,
    readonly name: string,
    readonly certain: boolean,
  ) {
    super();
  }

  override eq(other: AuthorMarker) {
    return this.color === other.color && this.name === other.name && this.certain === other.certain;
  }

  override toDOM() {
    const bar = document.createElement("div");
    bar.className = this.certain ? "author-bar" : "author-bar unsure";
    bar.style.setProperty("--color", this.color);
    bar.title = this.name;
    return bar;
  }
}

const language = new Compartment();

function createState({
  revision,
  colors,
  threads,
}: {
  revision: Revision;
  colors: AuthorColors;
  threads: ReadonlyMap<ThreadId, Thread>;
}) {
  const markers = revision.authors.map(
    (author) =>
      new AuthorMarker(
        colors.of(author),
        authorName(author, threads),
        author.kind === "thread" && author.certainty === "certain",
      ),
  );
  return EditorState.create({
    doc: revision.after ?? "",
    extensions: [
      gutter({
        class: "cm-authors",
        lineMarker(view, line) {
          const number = view.state.doc.lineAt(line.from).number;
          const author = revision.lines[number - 1] ?? null;
          return author === null ? null : (markers[author] ?? null);
        },
      }),
      lineNumbers(),
      highlightSpecialChars(),
      drawSelection(),
      syntaxHighlighting(classHighlighter),
      unifiedMergeView({
        original: revision.before ?? "",
        mergeControls: false,
        diffConfig: { scanLimit: 1000, timeout: 100 },
      }),
      language.of([]),
      EditorState.readOnly.of(true),
      EditorView.contentAttributes.of({ "aria-label": "File contents" }),
    ],
  });
}

/** Shows a file right after one change, with that change marked and scrolled into view. */
export function RevisionView({
  revision,
  path,
  colors,
  threads,
}: {
  revision: Revision;
  path: string;
  colors: AuthorColors;
  threads: ReadonlyMap<ThreadId, Thread>;
}) {
  const container = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView>(null);
  // Titles change while a thread runs. That is no reason to rebuild the editor.
  const names = useRef(threads);
  names.current = threads;

  useEffect(() => {
    if (!container.current) return;
    const editor = new EditorView({ parent: container.current });
    view.current = editor;
    return () => editor.destroy();
  }, []);

  useEffect(() => {
    const editor = view.current;
    if (!editor) return;
    const state = createState({ revision, colors, threads: names.current });
    editor.setState(state);
    const change = getChunks(state)?.chunks[0];
    if (change) {
      const position = Math.min(change.fromB, state.doc.length);
      editor.dispatch({ effects: EditorView.scrollIntoView(position, { y: "center" }) });
    }

    let current = true;
    const name = path.split("/").at(-1) ?? path;
    const description = LanguageDescription.matchFilename(languages, name);
    void description?.load().then(
      (support) => {
        if (current) editor.dispatch({ effects: language.reconfigure(support) });
      },
      // Without its grammar the file is still readable as plain text.
      () => {},
    );
    return () => {
      current = false;
    };
  }, [revision, path, colors]);

  return <div className="revision" ref={container} />;
}
