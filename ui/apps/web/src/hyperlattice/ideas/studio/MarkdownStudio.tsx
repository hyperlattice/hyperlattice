import type { ScopedThreadRef } from "@t3tools/contracts";
import {
  ChevronDownIcon,
  ChevronUpIcon,
  Code2Icon,
  EyeIcon,
  ListTreeIcon,
  MessageSquareIcon,
  SearchIcon,
  XIcon,
} from "lucide-react";
import { memo, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";

import { splitMarkdown } from "@t3tools/shared/markdownChunks";
import { useClientSettings } from "~/hooks/useSettings";
import { ChunkedMarkdown } from "../../../components/files/ChunkedMarkdown";
import { RenderedMarkdownFindContext } from "../../../components/files/RenderedMarkdownFind";
import { Button } from "../../../components/ui/button";
import { Input } from "../../../components/ui/input";
import { collectFindRuns, findRunRange } from "~/components/chat/threadFindHighlights";
import { locatePassage, matches, previewSpan } from "./passages";
import { OutlineSearch } from "./OutlineSearch";
import { studioOutline, type OutlineCache, type StudioHeading } from "./outline";
import { StudioComments, type PassageSelection } from "./StudioComments";
import {
  studioMatchStarts,
  studioPath,
  studioPattern,
  studioStorageKey,
  type StudioComment,
} from "./studio";

export type MarkdownStudioProps = {
  readonly cwd: string;
  readonly relativePath: string;
  readonly text: string;
  readonly threadRef: ScopedThreadRef;
  readonly readOnly: boolean;
  readonly workspaceMutationId: string | null;
  readonly onTaskListChange?: ((input: { markerOffset: number; checked: boolean }) => void) | undefined;
  readonly onChange: (text: string) => void;
  readonly onAskAgent: (prompt: string) => void;
};

const StudioPreview = memo(ChunkedMarkdown);
const PASSAGE_HIGHLIGHT = "hyperlattice-studio-passage";

function restoreLineEndings(original: string, source: string, value: string) {
  if (!original.includes("\r")) return value;
  if (!/\r(?!\n)|(?<!\r)\n/.test(original)) return value.replaceAll("\n", "\r\n");
  // Align unchanged trailing lines when a paste or deletion changes the line count.
  let oldEnd = source.length;
  let newEnd = value.length;
  while (oldEnd && newEnd && source[oldEnd - 1] === value[newEnd - 1]) {
    oldEnd--;
    newEnd--;
  }
  const countBreaks = (text: string, end: number) => {
    let count = 0;
    for (let i = 0; i < end; i++) if (text[i] === "\n") count++;
    return count;
  };
  const before = countBreaks(source, oldEnd);
  const after = countBreaks(value, newEnd);
  const breaks = /\r\n?|\n/g;
  const fallback = original.match(/\r\n?|\n/)?.[0] ?? "\n";
  let line = 0;
  return value.replace(/\n/g, () => {
    const index = line++;
    if (index >= before && index < after) return fallback;
    if (index === after) {
      for (let i = after; i < before; i++) breaks.exec(original);
    }
    return breaks.exec(original)?.[0] ?? fallback;
  });
}

function revealSource(editor: HTMLTextAreaElement, start: number, end = start) {
  editor.setSelectionRange(start, end);
  // Measure wrapped lines at the editor's actual width without changing its undo history.
  const mirror = editor.cloneNode(false) as HTMLTextAreaElement;
  mirror.removeAttribute("id");
  mirror.tabIndex = -1;
  mirror.style.cssText = `position:absolute;visibility:hidden;height:0;min-height:0;overflow:hidden;width:${editor.clientWidth}px`;
  mirror.value = editor.value.slice(0, start);
  editor.after(mirror);
  editor.scrollTop = mirror.scrollHeight - editor.clientHeight / 2;
  mirror.remove();
}

function formatSelection(event: KeyboardEvent<HTMLTextAreaElement>, onFailure: () => void) {
  const editor = event.currentTarget;
  if (editor.readOnly || event.nativeEvent.isComposing || event.keyCode === 229 ||
      event.altKey || event.shiftKey) return;
  if (!(event.ctrlKey || event.metaKey)) return;
  const key = event.key.toLowerCase();
  if (key !== "b" && key !== "i" && key !== "k") return;
  event.preventDefault();
  event.stopPropagation();
  const { selectionStart: start, selectionEnd: end, value } = editor;
  const selected = value.slice(start, end);
  const marker = key === "b" ? "**" : "*";
  const link = key === "k";
  const surroundedBy = (token: string) =>
    start >= token.length &&
    value.slice(start - token.length, start) === token &&
    value.startsWith(token, end);
  const unwrap = !link && surroundedBy(marker) &&
    (key === "b" || !surroundedBy("**") || surroundedBy("***"));
  if (unwrap) editor.setSelectionRange(start - marker.length, end + marker.length);
  const replacement = link ? `[${selected}](url)` : unwrap ? selected : marker + selected + marker;
  // Native insertion preserves undo and dispatches the editor's normal input event.
  if (!editor.ownerDocument.execCommand?.(replacement ? "insertText" : "delete", false, replacement)) {
    editor.setSelectionRange(start, end);
    onFailure();
    return;
  }
  const from = link ? (selected ? end + 3 : start + 1) : start + (unwrap ? -1 : 1) * marker.length;
  editor.setSelectionRange(from, from + (link && selected ? 3 : selected.length));
}

function jumpToHeading(root: HTMLElement, fragment: string) {
  // Let ChunkedMarkdown resolve duplicate ids and mount offscreen rows via its fragment handler.
  const list = root.querySelector<HTMLElement>("[data-file-content-focus]");
  if (list) {
    const anchor = root.ownerDocument.createElement("a");
    anchor.href = "#" + encodeURIComponent(fragment);
    anchor.hidden = true;
    anchor.onclick = (event) => event.preventDefault();
    list.append(anchor);
    anchor.click();
    anchor.remove();
    list.focus({ preventScroll: true });
    return;
  }
  const target = root.querySelector<HTMLElement>(`#${CSS.escape("user-content-" + fragment)}`);
  const section = root.closest("section");
  if (target && section) {
    section.scrollTop += target.getBoundingClientRect().top - section.getBoundingClientRect().top;
  }
  root.focus({ preventScroll: true });
}

// The preview mounts only a window of rows. Map the selected occurrence within its
// own row to the corresponding chunk, never to the first occurrence in the file.
function previewSpanInDocument(
  text: string,
  chunks: readonly { text: string }[],
  range: Range,
  passage: string,
) {
  const row = range.startContainer.parentElement?.closest<HTMLElement>("[data-markdown-find-row]");
  if (!row || !row.contains(range.endContainer)) return;
  const index = Number(row.dataset.markdownFindRow);
  const chunk = chunks[index];
  if (!chunk) return;
  let ordinal = -1;
  let count = 0;
  for (const run of collectFindRuns(row, true)) {
    for (const match of matches(run.text, passage)) {
      const candidate = findRunRange(run, match.index, match[0].length);
      if (candidate && range.compareBoundaryPoints(Range.START_TO_START, candidate) <= 0 &&
          range.compareBoundaryPoints(Range.END_TO_END, candidate) >= 0) ordinal = count;
      count++;
    }
  }
  const source = chunk.text.replace(/\r\n?/g, "\n");
  let at = 0;
  for (let i = 0; i < index; i++) at += chunks[i]!.text.replace(/\r\n?/g, "\n").length + 1;
  if (!text.startsWith(source, at)) return;
  // A multi-block selection can cross find runs. Only accept a unique chunk match.
  const span = ordinal < 0
    ? previewSpan(source, passage, 0, 1)
    : previewSpan(source, passage, ordinal, count);
  if (span) return { start: at + span.start, end: at + span.end };
}

export function MarkdownStudio(props: MarkdownStudioProps) {
  const storageKey = studioStorageKey(props.threadRef.environmentId, props.cwd, props.relativePath);
  const draftKey = JSON.stringify([storageKey, props.threadRef.threadId]);
  return <StudioFile key={draftKey} {...props} storageKey={storageKey} draftKey={draftKey} />;
}

function StudioFile(props: MarkdownStudioProps & { readonly storageKey: string; readonly draftKey: string }) {
  const { storageKey } = props;
  const path = studioPath(props.cwd, props.relativePath);
  const previewRef = useRef<HTMLDivElement>(null);
  const editorRef = useRef<HTMLTextAreaElement>(null);
  const sourcePosition = useRef<{
    start: number;
    end: number;
    direction: HTMLTextAreaElement["selectionDirection"];
    top: number;
    left: number;
  } | null>(null);
  const initialProgress = useRef(0);
  const searchRef = useRef<HTMLInputElement>(null);
  const [outlineOpen, setOutlineOpen] = useState(false);
  const commentsId = useId();
  const commentsToggle = useRef<HTMLButtonElement>(null);
  // Defer mounting comment cards until first use, then retain drafts and scroll position.
  const [commentsState, setCommentsState] = useState<"initial" | "open" | "closed">("initial");
  const commentsOpen = commentsState === "open";
  const composer = useRef<HTMLTextAreaElement>(null);
  const [openCount, setOpenCount] = useState(0);
  const [hasDrafts, setHasDrafts] = useState(false);
  const closeComments = () => {
    setCommentsState("closed");
    commentsToggle.current?.focus();
  };
  const jumpSearch = useRef(false);
  const [mode, setMode] = useState<"preview" | "edit">("preview");
  const [query, setQuery] = useState("");
  const [replaceOpen, setReplaceOpen] = useState(false);
  const [replacement, setReplacement] = useState("");
  const [activeHit, setActiveHit] = useState<{ index: number } | { after: number }>({ index: 0 });
  const previewStep = useRef<((direction: 1 | -1) => void) | null>(null);
  const [previewCount, setPreviewCount] = useState<{
    query: string;
    index: number;
    total: number;
  } | null>(null);
  const [selection, setSelection] = useState<PassageSelection | null>(null);
  const [missing, setMissing] = useState<{ id: string; source: string } | null>(null);
  const pendingPassage = useRef<{ start: number; end: number } | null>(null);
  const needle = query.trim();
  const large = props.text.length > 100_000;
  const searchableSource = mode === "edit" && large && needle ? props.text : null;
  const [settled, setSettled] = useState<{ needle: string; text: string | null } | null>(null);
  // Cancel the previous scan immediately and coalesce rapid input on large files.
  useEffect(() => {
    if (!large || !needle) {
      setSettled(null);
      return;
    }
    const timer = setTimeout(() => setSettled({ needle, text: searchableSource }), 120);
    return () => clearTimeout(timer);
  }, [large, needle, searchableSource]);
  const term = !large || (settled?.needle === needle && settled.text === searchableSource) ? needle : "";
  const toolbar = useMemo(
    () => ({
      query: term,
      focus: () => {
        searchRef.current?.focus();
        searchRef.current?.select();
      },
      stepRef: previewStep,
      onCount: setPreviewCount,
    }),
    [term],
  );
  const source = useMemo(
    () => props.text.replace(/\r\n?/g, "\n"),
    [props.text],
  );
  const sourceHits = useMemo(() => mode === "edit" ? studioMatchStarts(source, term) : [], [mode, source, term]);
  const sourceIndex = useMemo(() => {
    if ("index" in activeHit) return activeHit.index % (sourceHits.length || 1);
    return Math.max(0, sourceHits.findIndex((start) => start >= activeHit.after));
  }, [activeHit, sourceHits]);
  const [baseline, setBaseline] = useState<{ raw: string; source: string } | null>(null);
  const [editFailed, setEditFailed] = useState(false);
  const changeSource = (value: string) => {
    jumpSearch.current = false;
    setEditFailed(false);
    // Undo to the original text must also restore breaks deleted during this edit session.
    const original = !source.includes("\n") && baseline ? baseline.raw : props.text;
    props.onChange(value === baseline?.source ? baseline.raw : restoreLineEndings(original, source, value));
  };
  const math = useClientSettings((settings) => settings.mathRenderingEnabled);
  const chunks = useMemo(
    () => mode === "preview"
      ? splitMarkdown(props.text, undefined, { math, mathHtmlBlocks: true })
      : null,
    [mode, props.text, math],
  );
  const outlineToggle = useRef<HTMLButtonElement>(null);
  const outlineCache = useRef<OutlineCache>({});
  const [snapshot, setSnapshot] = useState<{
    text: string;
    math: boolean;
    headings: StudioHeading[];
  } | null>(null);
  const outline = snapshot?.text === props.text && snapshot.math === math ? snapshot.headings : null;
  useEffect(() => {
    if (!outlineOpen || outline) return;
    const text = props.text;
    const timer = setTimeout(() => {
      const headings = studioOutline(text, math, chunks ?? undefined, outlineCache.current);
      setSnapshot({ text, math, headings });
    }, snapshot ? 120 : 0);
    return () => clearTimeout(timer);
  }, [outlineOpen, outline, props.text, math, chunks, snapshot]);

  const navigateHeading = (heading: StudioHeading) => {
    if (!outline || (editorRef.current && editorRef.current.value !== source)) return;
    jumpSearch.current = false;
    setOutlineOpen(false);
    const editor = editorRef.current;
    if (editor) {
      editor.focus({ preventScroll: true });
      const offset = props.text.slice(0, heading.offset).replace(/\r\n/g, "\n").length;
      revealSource(editor, offset);
    } else if (previewRef.current) {
      jumpToHeading(previewRef.current, heading.fragment);
    }
  };
  const fileName = props.relativePath.split(/[\\/]/).at(-1) || props.relativePath;
  const resetSearch = (next: string) => {
    setActiveHit({ index: 0 });
    jumpSearch.current = next.trim().length > 0;
    setQuery(next);
  };
  const changeMode = (next: typeof mode) => {
    if (next === mode) return;
    const editor = editorRef.current;
    if (editor) {
      sourcePosition.current = {
        start: editor.selectionStart,
        end: editor.selectionEnd,
        direction: editor.selectionDirection,
        top: editor.scrollTop,
        left: editor.scrollLeft,
      };
      jumpSearch.current = false;
    } else if (!sourcePosition.current && !pendingPassage.current) {
      // Only approximate the first source view. ChunkedMarkdown restores its own row and offset.
      const list = previewRef.current?.querySelector<HTMLElement>("[data-file-content-focus]");
      const extent = list ? list.scrollHeight - list.clientHeight : 0;
      initialProgress.current = list && extent > 0 ? list.scrollTop / extent : 0;
    }
    // Keep the comment anchor without carrying a live Range across preview unmount.
    if (selection?.range) {
      setSelection({ passage: selection.passage, source: selection.source, span: selection.span });
    }
    setBaseline(next === "edit" ? { raw: props.text, source } : null);
    setEditFailed(false);
    setPreviewCount(null);
    setMode(next);
  };

  useLayoutEffect(() => {
    const editor = editorRef.current;
    if (mode !== "edit" || !editor) return;
    const target = pendingPassage.current;
    const saved = sourcePosition.current;
    if (target) {
      pendingPassage.current = null;
      editor.focus({ preventScroll: true });
      revealSource(editor, target.start, target.end);
    } else if (saved) {
      editor.setSelectionRange(saved.start, saved.end, saved.direction);
      editor.scrollTop = saved.top;
      editor.scrollLeft = saved.left;
    } else {
      editor.scrollTop = initialProgress.current * (editor.scrollHeight - editor.clientHeight);
    }
  }, [mode]);

  useEffect(() => {
    if (mode !== "edit" || !jumpSearch.current) return;
    const editor = editorRef.current;
    if (!editor || !term) return;
    jumpSearch.current = false;
    const start = sourceHits[sourceIndex];
    if (start === undefined) return;
    revealSource(editor, start, start + term.length);
  }, [mode, sourceHits, sourceIndex, activeHit, term]);

  const navigateComment = (comment: StudioComment) => {
    const target = locatePassage(source, comment.passage, comment.anchor);
    setMissing(target ? null : { id: comment.id, source });
    if (!target) return;
    jumpSearch.current = false;
    const editor = editorRef.current;
    if (editor) {
      editor.focus({ preventScroll: true });
      revealSource(editor, target.start, target.end);
    } else {
      pendingPassage.current = target;
      changeMode("edit");
    }
  };

  useEffect(() => {
    const range = selection?.range;
    const highlights = globalThis.CSS?.highlights;
    if (!range || !highlights || typeof Highlight === "undefined" ||
        !previewRef.current?.contains(range.commonAncestorContainer)) return;
    highlights.set(PASSAGE_HIGHLIGHT, new Highlight(range));
    return () => {
      highlights.delete(PASSAGE_HIGHLIGHT);
    };
  }, [mode, props.text, selection]);

  const preview = previewCount?.query === term ? previewCount : null;
  const counting = needle !== term || (mode === "preview" && !!term && !preview);
  const matchCount = mode === "edit" ? sourceHits.length : preview?.total ?? 0;
  const hitIndex = mode === "edit" ? sourceIndex : preview?.index ?? 0;
  const step = (direction: 1 | -1) => {
    if (!matchCount) return;
    if (mode === "preview") {
      previewStep.current?.(direction);
      return;
    }
    jumpSearch.current = true;
    setActiveHit({ index: (sourceIndex + direction + matchCount) % matchCount });
  };
  const closeSearch = () => {
    resetSearch("");
    setReplaceOpen(false);
    (editorRef.current ?? previewRef.current)?.focus({ preventScroll: true });
  };
  const replace = (all: boolean) => {
    const editor = editorRef.current;
    if (!editor || editor.readOnly || counting || !sourceHits.length || editor.value !== source) return;
    const start = sourceHits[sourceIndex]!;
    // Escape substitution tokens such as $& so both actions insert literal text.
    const next = all
      ? source.replace(studioPattern(term), replacement.replaceAll("$", "$$$$"))
      : replacement;
    const { selectionStart, selectionEnd } = editor;
    editor.focus({ preventScroll: true });
    editor.setSelectionRange(all ? 0 : start, all ? source.length : start + term.length);
    // One native edit for either operation. Never fall back to assigning the value (loses undo).
    if (!editor.ownerDocument.execCommand?.(next ? "insertText" : "delete", false, next)) {
      editor.setSelectionRange(selectionStart, selectionEnd);
      setEditFailed(true);
      return;
    }
    jumpSearch.current = !all;
    setActiveHit(all ? { index: 0 } : { after: start + replacement.length });
  };
  const capturePreview = () => {
    const root = previewRef.current;
    const selected = root?.ownerDocument.getSelection();
    if (!root || !chunks || !selected?.rangeCount || selected.isCollapsed) return;
    const range = selected.getRangeAt(0).cloneRange();
    if (!root.contains(range.commonAncestorContainer)) return;
    const passage = selected.toString().replace(/\s+/g, " ").trim();
    if (passage) {
      const span = previewSpanInDocument(source, chunks.chunks, range, passage);
      setSelection({ passage, source, range, span });
    }
  };
  return (
    <div
      className="@container/studio flex h-full min-h-0 min-w-0 flex-col bg-background text-foreground"
      onKeyDown={(event) => {
        if (event.defaultPrevented || event.nativeEvent.isComposing || event.keyCode === 229 ||
            !event.currentTarget.contains(event.target as Node)) return;
        if (event.altKey) {
          if (selection && (event.ctrlKey || event.metaKey) && event.code === "KeyM" &&
              (event.target === editorRef.current || previewRef.current?.contains(event.target as Node))) {
            event.preventDefault();
            event.stopPropagation();
            setCommentsState("open");
            composer.current?.focus();
          }
          return;
        }
        if ((event.ctrlKey || event.metaKey) && !event.shiftKey && event.key.toLowerCase() === "f") {
          event.preventDefault();
          event.stopPropagation();
          toolbar.focus();
        }
      }}
    >
      <style>{`
        ::highlight(${PASSAGE_HIGHLIGHT}) { background: color-mix(in oklab, var(--color-sky-400) 35%, transparent); }
      `}</style>
      <header className="flex max-h-[45%] shrink-0 flex-wrap items-center gap-2 overflow-auto border-b border-border px-3 py-2">
        <div className="min-w-0 flex-1">
          <div className="truncate text-sm font-medium">{fileName}</div>
          <div className="truncate text-xs text-muted-foreground">{props.relativePath}</div>
        </div>
        <div className="flex flex-wrap items-center gap-1">
          <Button
            type="button"
            size="xs"
            ref={outlineToggle}
            variant={outlineOpen ? "secondary" : "ghost"}
            aria-expanded={outlineOpen}
            title="Outline"
            aria-label="Outline"
            onClick={() => setOutlineOpen(!outlineOpen)}
          >
            <ListTreeIcon />
            <span className="hidden @md/studio:inline">Outline</span>
          </Button>
          <Button
            type="button"
            size="xs"
            variant={mode === "preview" ? "secondary" : "ghost"}
            aria-pressed={mode === "preview"}
            title="Preview"
            aria-label="Preview"
            onClick={() => changeMode("preview")}
          >
            <EyeIcon />
            <span className="hidden @md/studio:inline">Preview</span>
          </Button>
          <Button
            type="button"
            size="xs"
            variant={mode === "edit" ? "secondary" : "ghost"}
            aria-pressed={mode === "edit"}
            title={props.readOnly ? "Read-only source" : "Bold (Ctrl/⌘+B), italic (Ctrl/⌘+I), link (Ctrl/⌘+K)"}
            aria-label={props.readOnly ? "Source" : "Edit"}
            onClick={() => changeMode("edit")}
          >
            <Code2Icon />
            <span className="hidden @md/studio:inline">{props.readOnly ? "Source" : "Edit"}</span>
          </Button>
          <Button
            ref={commentsToggle}
            type="button"
            size="xs"
            variant={commentsOpen ? "secondary" : "ghost"}
            aria-expanded={commentsOpen}
            aria-controls={commentsId}
            aria-label={`Comments (${openCount} open${hasDrafts ? ", unsaved drafts" : ""})`}
            aria-keyshortcuts="Control+Alt+m Meta+Alt+m"
            title={commentsOpen ? "Hide comments" : selection ? "Comment on selection (Ctrl/⌘+Alt+M)" : "Show comments"}
            onClick={() => commentsOpen ? closeComments() : setCommentsState("open")}
          >
            <MessageSquareIcon />
            <span className="tabular-nums">{openCount}</span>
            {hasDrafts && <span className="text-xs">Draft</span>}
          </Button>
        </div>
        <label className="flex min-w-32 flex-1 items-center gap-1.5 sm:max-w-72">
          <SearchIcon className="size-3.5 shrink-0 text-muted-foreground" />
          <Input
            ref={searchRef}
            size="compact"
            type="search"
            value={query}
            placeholder="Search"
            aria-label="Search document"
            aria-keyshortcuts="Control+f Meta+f"
            title="Enter for next, Shift+Enter for previous, Escape to clear"
            onChange={(event) => resetSearch(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.nativeEvent.isComposing || event.keyCode === 229) return;
              if (event.key !== "Enter" && event.key !== "Escape") return;
              event.preventDefault();
              event.stopPropagation();
              if (event.key === "Escape") closeSearch();
              else step(event.shiftKey ? -1 : 1);
            }}
          />
        </label>
        <div className="flex items-center gap-1 text-xs text-muted-foreground">
          <span role="status" aria-atomic="true" className="tabular-nums">
            {!needle
              ? ""
              : counting
                ? "Searching..."
                : matchCount === 0
                  ? "No matches"
                  : `${(hitIndex % matchCount) + 1} of ${matchCount}`}
          </span>
          <Button
            type="button"
            size="icon-xs"
            variant="ghost"
            aria-label="Previous match"
            disabled={matchCount === 0}
            title="Previous match (Shift+Enter)"
            onClick={() => step(-1)}
          >
            <ChevronUpIcon />
          </Button>
          <Button
            type="button"
            size="icon-xs"
            variant="ghost"
            aria-label="Next match"
            disabled={matchCount === 0}
            title="Next match (Enter)"
            onClick={() => step(1)}
          >
            <ChevronDownIcon />
          </Button>
          {mode === "edit" && !props.readOnly && (
            <Button
              type="button"
              size="xs"
              variant={replaceOpen ? "secondary" : "ghost"}
              aria-expanded={replaceOpen}
              onClick={() => setReplaceOpen(!replaceOpen)}
            >
              Replace
            </Button>
          )}
          {query && (
            <Button
              type="button"
              size="icon-xs"
              variant="ghost"
              aria-label="Clear search"
              onClick={closeSearch}
            >
              <XIcon />
            </Button>
          )}
        </div>
        {mode === "edit" && !props.readOnly && replaceOpen && (
          <div className="flex w-full flex-wrap items-center justify-end gap-1.5">
            <Input
              size="compact"
              className="min-w-32 max-w-72 flex-1"
              placeholder="Replace with"
              aria-label="Replace with"
              value={replacement}
              onChange={(event) => setReplacement(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing || event.keyCode === 229) return;
                if (event.key !== "Enter" && event.key !== "Escape") return;
                event.preventDefault();
                event.stopPropagation();
                if (event.key === "Escape") closeSearch();
                else replace(false);
              }}
            />
            <Button
              type="button"
              size="xs"
              variant="outline"
              disabled={!matchCount}
              onClick={() => replace(false)}
            >
              Replace current
            </Button>
            <Button
              type="button"
              size="xs"
              variant="outline"
              disabled={!matchCount}
              onClick={() => replace(true)}
            >
              Replace all ({matchCount})
            </Button>
          </div>
        )}
        {editFailed && (
          <span role="alert" className="text-xs text-destructive">
            Browser editing command unavailable. Edit the source directly.
          </span>
        )}
        {outlineOpen && (
          <nav aria-label="Document outline" className="flex w-full items-center gap-2 text-xs">
            {!outline ? (
              <span role="status">Reading headings...</span>
            ) : outline.length > 100 ? (
              <OutlineSearch
                key={mode}
                headings={outline}
                preview={mode === "preview"}
                onJump={navigateHeading}
                onClose={() => {
                  setOutlineOpen(false);
                  outlineToggle.current?.focus();
                }}
              />
            ) : outline.length ? (
              <select
                aria-label="Jump to heading"
                className="h-7 min-w-0 flex-1 rounded-md border border-input bg-background px-2"
                value=""
                onChange={(event) => {
                  const heading = outline[Number(event.currentTarget.value)];
                  if (heading) navigateHeading(heading);
                }}
              >
                <option disabled value="">Jump to heading ({outline.length})</option>
                {outline.map((heading, index) => (
                  <option
                    key={heading.offset}
                    value={index}
                    disabled={!heading.fragment && mode === "preview"}
                  >
                    {"\u00a0\u00a0".repeat(heading.level - 1)}H{heading.level} {heading.label}
                  </option>
                ))}
              </select>
            ) : <span className="text-muted-foreground">No headings</span>}
          </nav>
        )}
      </header>

      <div className="flex min-h-0 flex-1 flex-col @3xl/studio:flex-row">
        <section className="min-h-0 min-w-0 flex-1 overflow-auto">
          {mode === "edit" ? (
            <textarea
              ref={editorRef}
              className="block h-full w-full resize-none bg-transparent px-6 py-5 font-mono text-sm leading-relaxed outline-none"
              value={source}
              readOnly={props.readOnly}
              spellCheck={false}
              aria-label="Markdown source"
              aria-keyshortcuts="Control+b Meta+b Control+i Meta+i Control+k Meta+k"
              onKeyDown={(event) => formatSelection(event, () => setEditFailed(true))}
              onFocus={() => setOutlineOpen(false)}
              onChange={(event) => changeSource(event.currentTarget.value)}
              onSelect={(event) => {
                const field = event.currentTarget;
                const passage = field.value.slice(field.selectionStart, field.selectionEnd).replace(/\s+/g, " ").trim();
                if (passage) setSelection({
                  passage,
                  source: field.value,
                  span: { start: field.selectionStart, end: field.selectionEnd },
                });
              }}
            />
          ) : (
            <div
              ref={previewRef}
              tabIndex={-1}
              className="flex h-full flex-col"
              onMouseUp={capturePreview}
              onKeyUp={capturePreview}
            >
              <RenderedMarkdownFindContext value={toolbar}>
                {chunks && (
                  <StudioPreview
                    {...chunks}
                    cwd={props.cwd}
                    relativePath={props.relativePath}
                    threadRef={props.threadRef}
                    workspaceMutationId={props.workspaceMutationId}
                    onTaskListChange={props.readOnly ? undefined : props.onTaskListChange}
                  />
                )}
              </RenderedMarkdownFindContext>
            </div>
          )}
        </section>

        <StudioComments
          id={commentsId}
          state={commentsState}
          composer={composer}
          onOpenCount={setOpenCount}
          onHasDrafts={setHasDrafts}
          draftKey={props.draftKey}
          source={source}
          onClose={closeComments}
          storageKey={storageKey}
          environmentId={props.threadRef.environmentId}
          path={path}
          relativePath={props.relativePath}
          selection={selection}
          onClearSelection={() => setSelection(null)}
          missingId={missing?.source === source ? missing.id : null}
          onNavigate={navigateComment}
          onAskAgent={props.onAskAgent}
        />
      </div>
    </div>
  );
}
