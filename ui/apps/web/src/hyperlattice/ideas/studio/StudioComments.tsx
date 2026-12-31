import { CopyIcon, MessageSquareIcon, SearchIcon, XIcon } from "lucide-react";
import { memo, useCallback, useEffect, useMemo, useRef, useState, type RefObject } from "react";

import { Button } from "../../../components/ui/button";
import { Input } from "../../../components/ui/input";
import { useCopyToClipboard } from "../../../hooks/useCopyToClipboard";
import { anchorAt, locatePassage, type PassageAnchor } from "./passages";
import {
  addComment,
  addReply,
  askAgentPrompt,
  editComment,
  importLegacyComments,
  legacyCommentCount,
  listComments,
  resolveComment,
  STUDIO_STORAGE_KEY,
  type StudioComment,
} from "./studio";

export type PassageSelection = {
  passage: string;
  source: string;
  span?: { start: number; end: number } | undefined;
  range?: Range;
};

type CardDraft = {
  comment: StudioComment;
  reply: string;
  replyOriginal?: string | undefined;
  edit: { body: string; original: string } | null;
};

type NewDraft = { body: string; passage: string; anchor: PassageAnchor | null };
type Snapshot = { pending: string | null; cards: string[]; size: number };

function reviewMarkdown(relativePath: string, comments: ReadonlySet<StudioComment>) {
  const sections = [`# Review of ${relativePath}`];
  for (const comment of comments) {
    sections.push(
      `## ${comment.resolved ? "Resolved" : "Open"}`,
      `> ${comment.passage.replace(/\r\n?|\n/g, "\n> ")}`,
      comment.body,
    );
    for (const reply of comment.replies) {
      sections.push(`**${reply.author === "agent" ? "Agent" : "You"} replied:** ${reply.body}`);
    }
  }
  return sections.join("\n\n");
}

// Serialized in this renderer only. Detach selected substrings from their source
// documents and bound both the number of files and total UTF-16 code units.
const recovery = new Map<string, Snapshot>();
const maxCharacters = 2_000_000;

// Draft updates replace the changed object, so unchanged drafts can reuse their JSON.
const serialized = new WeakMap<NewDraft | CardDraft, string>();

function serialize(draft: NewDraft | CardDraft) {
  const cached = serialized.get(draft);
  if (cached !== undefined) return cached;
  const value = JSON.stringify(draft);
  serialized.set(draft, value);
  return value;
}

function restore<T extends NewDraft | CardDraft>(value: string) {
  const draft = JSON.parse(value) as T;
  serialized.set(draft, value);
  return draft;
}

function remember(key: string, pending: NewDraft | null, cards: Map<string, CardDraft>) {
  recovery.delete(key);
  if (!pending && !cards.size) return true;
  const value = pending && serialize(pending);
  let size = key.length + (value?.length ?? 0);
  const entries = Array.from(cards.values(), serialize);
  for (const entry of entries) size += entry.length;
  if (size > maxCharacters) return false;
  recovery.set(key, { pending: value, cards: entries, size });
  let total = 0;
  for (const data of recovery.values()) total += data.size;
  for (const [id, data] of recovery) {
    if (recovery.size <= 24 && total <= maxCharacters) break;
    recovery.delete(id);
    total -= data.size;
  }
  return true;
}

const CommentCard = memo(function CommentCard(props: {
  readonly draft: CardDraft | undefined;
  readonly onDraft: (draft: CardDraft) => void;
  readonly unavailable: boolean;
  readonly outsideFilter: boolean;
  readonly storageKey: string;
  readonly comment: StudioComment;
  readonly onNavigate: (comment: StudioComment) => void;
  readonly missing: boolean;
  readonly draftSource: string | null;
  readonly onAskAgent: (prompt: string) => void;
  readonly onChanged: (message: string, reload?: boolean) => void;
  readonly relativePath: string;
}) {
  const { comment, storageKey } = props;
  const { reply, edit } = props.draft ?? { reply: "", edit: null };
  const [failure, setFailure] = useState<"reply" | "edit" | "status" | null>(null);
  const conflict = edit && edit.original !== comment.body;
  const replyChanged = reply && props.draft?.replyOriginal !== comment.body;
  const { draftSource } = props;
  const missingDraftPassage = useMemo(
    () => draftSource !== null && !locatePassage(draftSource, comment.passage, comment.anchor),
    [draftSource, comment.passage, comment.anchor],
  );
  const save = (result: StudioComment | null, action: "reply" | "edit" | "status") => {
    setFailure(result ? null : action);
    if (result) {
      props.onDraft({
        comment: result,
        reply: action === "reply" ? "" : reply,
        edit: action === "edit" ? null : edit,
      });
      const status = result.resolved ? "Comment resolved." : "Comment reopened.";
      props.onChanged(action === "status" ? status : action === "edit" ? "Edit saved." : "Reply saved.");
    } else {
      // Refresh stale edits for comparison, but keep failed status controls available.
      props.onChanged("", action === "edit");
    }
  };
  return (
    <article
      className={`rounded-lg border px-3 py-2.5 ${
        comment.resolved ? "border-border/50 bg-muted/30 opacity-70" : "border-border bg-card"
      }`}
    >
      {props.outsideFilter && (
        <p className="mb-1 text-xs font-medium text-muted-foreground">Unsaved draft · Outside filter</p>
      )}
      <blockquote className="border-s-2 border-amber-500/70 ps-2 text-xs text-muted-foreground">
        {comment.passage}
      </blockquote>
      {(props.missing || missingDraftPassage) && (
        <p role="status" className="mt-1 text-xs text-amber-600">
          Passage missing or ambiguous in this version.
        </p>
      )}
      <p className="mt-2 text-sm text-foreground">{comment.body}</p>
      {props.unavailable && (
        <p role="alert" className="mt-2 text-xs text-destructive">
          This thread is unavailable. Copy your draft before closing the file.
        </p>
      )}
      {edit && (
        <form
          className="mt-2 space-y-2"
          onSubmit={(event) => {
            event.preventDefault();
            save(editComment(comment.id, edit.body, comment.body, storageKey), "edit");
          }}
        >
          <textarea
            className="min-h-16 w-full rounded-md border border-input bg-background p-2 text-sm"
            aria-label="Edit comment"
            value={edit.body}
            onChange={(event) => props.onDraft({
              comment, reply, edit: { ...edit, body: event.currentTarget.value },
            })}
          />
          {conflict && (
            <p role="alert" className="text-xs text-amber-600">
              The comment changed in another window. Review the latest text above before replacing it.
            </p>
          )}
          <Button type="submit" size="xs" disabled={!edit.body.trim()}>
            {conflict ? "Replace latest comment" : failure === "edit" ? "Retry edit" : "Save edit"}
          </Button>
          <Button type="button" size="xs" variant="ghost" onClick={() => {
            props.onDraft({ comment, reply, edit: null });
            if (failure === "edit") setFailure(null);
          }}>
            Discard edit
          </Button>
        </form>
      )}
      {comment.replies.length > 0 ? (
        <ul className="mt-2 space-y-1.5">
          {comment.replies.map((item) => (
            <li
              key={item.id}
              className={`rounded-md px-2 py-1.5 text-xs ${
                item.author === "agent" ? "bg-primary/8 text-foreground" : "bg-muted/60"
              }`}
            >
              <span className="font-medium">{item.author === "agent" ? "Agent" : "You"}</span>
              <span className="ms-1.5">{item.body}</span>
            </li>
          ))}
        </ul>
      ) : null}
      <div className="mt-2 flex flex-wrap gap-1.5">
        <Button type="button" size="xs" variant="secondary" onClick={() => props.onNavigate(comment)}>
          Go to source
        </Button>
        {!edit && !props.unavailable && (
          <Button
            type="button"
            size="xs"
            variant="ghost"
            onClick={() => props.onDraft({
              comment, reply, edit: { body: comment.body, original: comment.body },
            })}
          >
            Edit
          </Button>
        )}
        <Button
          type="button"
          size="xs"
          variant="outline"
          onClick={() =>
            props.onAskAgent(
              askAgentPrompt({
                path: props.relativePath,
                passage: comment.passage,
                comment: comment.body,
              }),
            )
          }
        >
          Ask agent
        </Button>
        <Button
          type="button"
          size="xs"
          variant="ghost"
          onClick={() => {
            save(resolveComment(comment.id, !comment.resolved, storageKey), "status");
          }}
        >
          {failure === "status" && "Retry "}
          {comment.resolved ? "Reopen" : "Resolve"}
        </Button>
      </div>
      {replyChanged && (
        <p role="alert" className="mt-2 text-xs text-amber-600">
          This comment changed while you were replying. Review the latest text above.
        </p>
      )}
      <form
        className="mt-2 flex flex-wrap gap-1.5"
        onSubmit={(event) => {
          event.preventDefault();
          save(addReply(comment.id, reply, "user", storageKey), "reply");
        }}
      >
        <Input
          size="compact"
          className="min-w-24 flex-1"
          value={reply}
          placeholder="Reply on this passage"
          aria-label="Reply on this passage"
          onChange={(event) => props.onDraft({ comment, edit, reply: event.currentTarget.value })}
        />
        <Button type="submit" size="xs" variant="secondary" disabled={reply.trim().length === 0}>
          {failure === "reply" ? "Retry reply" : "Reply"}
        </Button>
        {reply && (
          <Button type="button" size="xs" variant="ghost" onClick={() => {
            props.onDraft({ comment, edit, reply: "" });
            if (failure === "reply") setFailure(null);
          }}>
            Discard reply
          </Button>
        )}
      </form>
      {failure && (
        <p role="alert" className="mt-2 text-xs text-destructive">
          Could not verify the {failure === "status" ? "status change" : failure}. Check local storage and try again.
        </p>
      )}
    </article>
  );
});

export function StudioComments(props: {
  readonly id: string;
  readonly state: "initial" | "open" | "closed";
  readonly composer: RefObject<HTMLTextAreaElement | null>;
  readonly onOpenCount: (count: number) => void;
  readonly onHasDrafts: (value: boolean) => void;
  readonly draftKey: string;
  readonly source: string;
  readonly onClose: () => void;
  readonly storageKey: string;
  readonly environmentId: string;
  readonly path: string;
  readonly relativePath: string;
  readonly selection: PassageSelection | null;
  readonly onClearSelection: () => void;
  readonly missingId: string | null;
  readonly onNavigate: (comment: StudioComment) => void;
  readonly onAskAgent: (prompt: string) => void;
}) {
  const { storageKey, path, composer, onOpenCount } = props;
  const open = props.state === "open";
  const panel = useRef<HTMLElement>(null);
  const searchToggle = useRef<HTMLButtonElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (open) (composer.current ?? panel.current)?.focus();
  }, [open, composer]);
  const { draftKey, onHasDrafts, source } = props;
  const [draftState, setDrafts] = useState(() => {
    const saved = recovery.get(draftKey);
    const drafts = new Map<string, CardDraft>();
    for (const value of saved?.cards ?? []) {
      const card = restore<CardDraft>(value);
      drafts.set(card.comment.id, card);
    }
    return { pending: saved?.pending ? restore<NewDraft>(saved.pending) : null, drafts };
  });
  const { pending, drafts } = draftState;
  const latest = useRef(draftState);
  const [recoverable, setRecoverable] = useState(true);
  const hasDrafts = !!pending || drafts.size > 0;
  useEffect(() => onHasDrafts(hasDrafts), [hasDrafts, onHasDrafts]);
  const passage = pending?.passage ?? props.selection?.passage ?? "";
  const draft = pending?.body ?? "";
  const anchor = pending?.anchor;
  const missingPassage = useMemo(
    () => anchor !== undefined && !locatePassage(source, passage, anchor),
    [source, passage, anchor],
  );
  const updateDrafts = useCallback((next: typeof draftState) => {
    // Ask agent can unmount the file in this same event, before effects run.
    latest.current = next;
    setRecoverable(remember(draftKey, next.pending, next.drafts));
    setDrafts(next);
  }, [draftKey]);
  const setPending = (next: NewDraft | null) =>
    updateDrafts({ pending: next, drafts: latest.current.drafts });
  const [commentFailed, setCommentFailed] = useState(false);
  const updateDraft = useCallback((next: CardDraft) => {
    const { pending, drafts } = latest.current;
    const updated = new Map(drafts);
    const { id, body } = next.comment;
    if (next.reply || next.edit) {
      updated.set(id, {
        ...next,
        comment: { ...next.comment, replies: [] },
        replyOriginal: next.reply ? drafts.get(id)?.replyOriginal ?? body : undefined,
      });
    } else updated.delete(id);
    updateDrafts({ pending, drafts: updated });
  }, [updateDrafts]);
  const [filter, setFilter] = useState<"open" | "resolved" | "all">("open");
  const [search, setSearch] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const [importResult, setImportResult] = useState<number | null | undefined>(undefined);
  const [notice, setNotice] = useState("");
  const { copyToClipboard } = useCopyToClipboard({
    onCopy: () => setNotice("Review copied."),
    onError: () => setNotice("Could not copy the review. Try again."),
  });
  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(""), 3000);
    return () => window.clearTimeout(timer);
  }, [notice, revision]);
  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (event.key === null || event.key === storageKey || event.key === STUDIO_STORAGE_KEY) {
        setRevision((value) => value + 1);
        setImportResult(undefined);
        setNotice("");
      }
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, [storageKey]);
  const comments = useMemo(
    () => listComments(path, undefined, storageKey),
    [path, storageKey, revision],
  );
  useEffect(() => {
    onOpenCount(comments.filter((comment) => !comment.resolved).length);
  }, [comments, onOpenCount]);
  const legacyCount = useMemo(
    () => open ? legacyCommentCount(path, comments) : 0,
    [open, path, comments],
  );
  const searching = search !== null;
  const query = search?.trim().toLowerCase() ?? "";
  const searchText = useMemo(() => {
    if (!searching) return [];
    return comments.map(({ body, passage, replies }) =>
      [body, passage, ...replies.map((reply) => reply.body)].join("\n").toLowerCase(),
    );
  }, [comments, searching]);
  const { counts, matches } = useMemo(() => {
    const counts = { open: 0, resolved: 0, all: 0 };
    const matches = new Set<StudioComment>();
    comments.forEach((comment, index) => {
      if (query && !searchText[index]?.includes(query)) return;
      const status = comment.resolved ? "resolved" : "open";
      counts[status]++;
      counts.all++;
      if (filter === "all" || filter === status) matches.add(comment);
    });
    return { counts, matches };
  }, [comments, filter, query, searchText]);

  const refresh = useCallback((message = "", reload = true) => {
    setNotice(message);
    if (reload) setRevision((value) => value + 1);
  }, []);

  // Keep active drafts accessible even if a remote resolve or clear hides their thread.
  const commentIds = useMemo(() => new Set(comments.map(({ id }) => id)), [comments]);
  if (props.state === "initial") return <aside id={props.id} hidden />;
  const visibleComments = comments.filter(
    (comment) => matches.has(comment) || drafts.has(comment.id),
  );
  for (const [id, card] of drafts) {
    if (!commentIds.has(id)) visibleComments.push(card.comment);
  }

  const saveComment = () => {
    if (!pending) return false;
    const saved = addComment({ path, ...pending }, storageKey);
    setCommentFailed(!saved);
    if (!saved) {
      setNotice("");
      return false;
    }
    setPending(null);
    setSearch(null);
    if (filter === "resolved") setFilter("open");
    refresh("Comment saved.");
    return true;
  };

  return (
    <aside
      id={props.id}
      ref={panel}
      data-studio-comments=""
      hidden={!open}
      tabIndex={-1}
      aria-label="Comments"
      className="max-h-[40%] w-full shrink-0 overflow-auto border-t border-border wrap-anywhere focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring @3xl/studio:max-h-none @3xl/studio:w-80 @3xl/studio:border-s @3xl/studio:border-t-0"
      onKeyDown={(event) => {
        if (event.defaultPrevented || event.nativeEvent.isComposing || event.keyCode === 229) return;
        if (comments.length && (event.ctrlKey || event.metaKey) && !event.altKey &&
            !event.shiftKey && event.key.toLowerCase() === "f") {
          event.preventDefault();
          event.stopPropagation();
          setSearch(search ?? "");
          searchInput.current?.focus();
          searchInput.current?.select();
          return;
        }
        if (event.key !== "Escape") return;
        event.preventDefault();
        event.stopPropagation();
        props.onClose();
      }}
    >
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border px-3 py-2">
        <div className="flex items-center gap-1.5 text-sm font-medium">
          <MessageSquareIcon className="size-3.5" />
          Comments
          <Button
            type="button"
            size="icon-xs"
            variant="ghost"
            aria-label="Copy review"
            title="Copy review as Markdown (saved comments matching the filters)"
            disabled={matches.size === 0}
            onClick={() => copyToClipboard(reviewMarkdown(props.relativePath, matches))}
          >
            <CopyIcon />
          </Button>
        </div>
        {comments.length > 0 && (
          <div className="flex items-center gap-1">
            <Button
              type="button"
              size="icon-xs"
              variant="ghost"
              ref={searchToggle}
              aria-label={searching ? "Close comment search" : "Search comments"}
              aria-expanded={searching}
              onClick={() => setSearch(searching ? null : "")}
            >
              {searching ? <XIcon /> : <SearchIcon />}
            </Button>
            <select
              aria-label="Filter comments"
              className="h-7 rounded-md border border-input bg-background px-2 text-xs"
              value={filter}
              onChange={(event) => setFilter(event.currentTarget.value as typeof filter)}
            >
              <option value="open">Open ({counts.open})</option>
              <option value="resolved">Resolved ({counts.resolved})</option>
              <option value="all">All ({counts.all})</option>
            </select>
          </div>
        )}
      </div>
      {comments.length > 0 && searching && (
        <div className="px-3 pt-2">
          <Input
            autoFocus
            ref={searchInput}
            type="search"
            size="compact"
            aria-label="Search comments, passages and replies"
            placeholder="Search comments, passages and replies"
            value={search}
            onChange={(event) => setSearch(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key !== "Escape" || event.nativeEvent.isComposing || event.keyCode === 229) return;
              event.preventDefault();
              event.stopPropagation();
              setSearch(null);
              searchToggle.current?.focus();
            }}
          />
        </div>
      )}

      <p role="status" className="px-3 text-xs text-muted-foreground">
        {notice}
      </p>
      {!recoverable && (
        <p role="alert" className="px-3 text-xs text-amber-600">
          These drafts exceed the session limit. Copy them before closing this file.
        </p>
      )}
      <div className="border-b border-border px-3 py-2">
        {passage ? (
          <form
            className="space-y-2"
            onSubmit={(event) => {
              event.preventDefault();
              saveComment();
            }}
          >
            <p className="text-xs text-muted-foreground">Selected passage</p>
            <blockquote className="rounded-md bg-muted/50 px-2 py-1.5 text-xs">{passage}</blockquote>
            {missingPassage && (
              <p role="alert" className="text-xs text-amber-600">
                Passage missing or ambiguous in this version. Saving keeps the original anchor.
              </p>
            )}
            <textarea
              ref={composer}
              className="min-h-16 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm focus-visible:ring-2 focus-visible:ring-ring"
              value={draft}
              placeholder="Comment on this passage"
              aria-label="Comment on this passage"
              onChange={(event) => {
                const body = event.currentTarget.value;
                if (!body) {
                  setPending(null);
                  setCommentFailed(false);
                } else if (pending) setPending({ ...pending, body });
                else if (props.selection) {
                  const { source, span } = props.selection;
                  setPending({
                    body, passage,
                    anchor: span ? anchorAt(source, span.start, span.end) : null,
                  });
                }
              }}
            />
            {commentFailed && (
              <p role="alert" className="text-xs text-destructive">
                Could not verify the comment. Check local storage and try again.
              </p>
            )}
            <div className="flex flex-wrap gap-1.5">
              <Button type="submit" size="xs" disabled={draft.trim().length === 0}>
                {commentFailed ? "Retry comment" : "Add comment"}
              </Button>
              <Button
                type="button"
                size="xs"
                variant="outline"
                disabled={draft.trim().length === 0}
                onClick={() => {
                  if (!saveComment()) return;
                  props.onAskAgent(
                    askAgentPrompt({
                      path: props.relativePath,
                      passage,
                      comment: draft,
                    }),
                  );
                }}
              >
                Ask agent
              </Button>
              <Button type="button" size="xs" variant="ghost"
                onClick={() => {
                  setPending(null);
                  setCommentFailed(false);
                  props.onClearSelection();
                }}>
                {pending ? "Discard draft" : "Clear"}
              </Button>
            </div>
          </form>
        ) : (
          <p className="text-xs text-muted-foreground">
            Select a passage in the document, then comment. The agent can reply on that thread.
          </p>
        )}
      </div>

      <div className="space-y-2 px-3 py-2">
        {legacyCount > 0 && (
          <div className="space-y-2 rounded-md border border-border p-2 text-xs">
            <p>
              Older comments match this path. Their original environment is unknown.
              Importing keeps the originals.
            </p>
            <p className="break-all text-muted-foreground">
              Destination environment: {props.environmentId}
              <br />
              File: {path}
            </p>
            <Button
              type="button"
              size="xs"
              variant="outline"
              onClick={() => {
                const count = importLegacyComments(path, storageKey);
                setImportResult(count);
                if (count === null) return;
                if (count > 0) {
                  setFilter("all");
                  setSearch(null);
                }
                refresh();
              }}
            >
              Import {legacyCount} {legacyCount === 1 ? "comment" : "comments"}
            </Button>
          </div>
        )}
        {importResult === null ? (
          <p role="alert" className="text-xs text-destructive">
            Couldn’t verify the import. The originals are safe. Try again.
          </p>
        ) : importResult !== undefined && importResult > 0 ? (
          <p role="status" className="text-xs text-muted-foreground">
            Imported {importResult} {importResult === 1 ? "comment" : "comments"}.
          </p>
        ) : null}
        {counts[filter] === 0 && (comments.length > 0 || drafts.size === 0) && (
          <p role="status" className="text-xs text-muted-foreground">
            {!comments.length
              ? "No comments on this file yet."
              : query
                ? "No matching comments in this filter."
                : `No ${filter} comments.`}
          </p>
        )}
        {visibleComments.map((comment) => (
          <CommentCard
            key={comment.id}
            storageKey={storageKey}
            comment={comment}
            draft={drafts.get(comment.id)}
            draftSource={open && drafts.has(comment.id) ? source : null}
            onDraft={updateDraft}
            unavailable={!commentIds.has(comment.id)}
            outsideFilter={!matches.has(comment)}
            missing={props.missingId === comment.id}
            onNavigate={props.onNavigate}
            relativePath={props.relativePath}
            onAskAgent={props.onAskAgent}
            onChanged={refresh}
          />
        ))}
      </div>
    </aside>
  );
}
