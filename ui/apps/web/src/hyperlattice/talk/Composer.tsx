import type { ScopedThreadRef } from "@t3tools/contracts";
import { formatHostedThreadLink } from "@t3tools/shared/threadLinks";
import { ArrowUpIcon, MessagesSquareIcon, PlusIcon, XIcon } from "lucide-react";
import { type KeyboardEvent, useEffect, useRef, useState } from "react";

import { Button } from "../../components/ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../../components/ui/menu";
import { configuredHostedAppUrl } from "../../hostedPairing";
import { useQuietThreadShells } from "../../state/entities";
import { describe } from "../links";
import { Problem } from "../people/parts";
import { type MessageId, newMessageId, type PersonId, say } from "./talks";

const RECENT = 12;
/** As in crates/daemon/src/links/talk.rs. */
const MAX_CHARACTERS = 4000;

type Linked = ScopedThreadRef & { title: string };
type Draft = { text: string; threads: Linked[] };

/** What you haven't sent yet stays while the app is open. */
const drafts = new Map<string, Draft>();
const EMPTY: Draft = { text: "", threads: [] };

export function Composer({
  person,
  replyTo,
  placeholder,
  disabled,
  onSent,
}: {
  person: PersonId;
  replyTo: MessageId | null;
  placeholder: string;
  /** Why nothing can be sent now. */
  disabled: string | null;
  onSent: () => void;
}) {
  const key = `${person}:${replyTo ?? ""}`;
  const [draft, setDraft] = useState(() => drafts.get(key) ?? EMPTY);
  const [problem, setProblem] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /** Kept when sending fails, so that a second try can't send it twice. */
  const attempt = useRef<{ id: MessageId; text: string } | null>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  const change = (next: Draft) => {
    if (next.text === "" && next.threads.length === 0) drafts.delete(key);
    else drafts.set(key, next);
    setDraft(next);
  };
  useEffect(() => field.current?.focus(), []);

  const text = [
    draft.text.trim(),
    draft.threads
      .map(({ title, ...ref }) => formatHostedThreadLink(ref, title, configuredHostedAppUrl()))
      .join("\n"),
  ]
    .filter(Boolean)
    .join("\n\n");
  const over = [...text].length - MAX_CHARACTERS;
  const ready = text !== "" && over <= 0 && !busy && disabled === null;

  const send = async () => {
    if (!ready) return;
    if (attempt.current?.text !== text) attempt.current = { id: newMessageId(), text };
    setBusy(true);
    setProblem(null);
    try {
      await say.tell(person, attempt.current.id, text, replyTo);
      attempt.current = null;
      change(EMPTY);
      onSent();
    } catch (error) {
      setProblem(describe(error));
    } finally {
      setBusy(false);
    }
  };
  const onKeyDown = (event: KeyboardEvent) => {
    // Enter also confirms a word in an input method.
    if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
    event.preventDefault();
    void send();
  };

  return (
    <div className="shrink-0 space-y-1.5 px-4 pb-4">
      <Problem>{problem}</Problem>
      <div className="rounded-2xl border border-border bg-card p-2 shadow-xs/5 transition-colors focus-within:border-ring">
        <textarea
          ref={field}
          aria-label={placeholder}
          placeholder={disabled ?? placeholder}
          disabled={disabled !== null}
          rows={1}
          value={draft.text}
          onChange={(event) => change({ ...draft, text: event.target.value })}
          onKeyDown={onKeyDown}
          className="field-sizing-content block max-h-60 min-h-9 w-full resize-none bg-transparent px-2 py-1.5 text-sm outline-none wrap-anywhere placeholder:text-muted-foreground disabled:cursor-not-allowed"
        />
        {draft.threads.length > 0 ? (
          <ul className="flex flex-wrap gap-1.5 px-1.5 py-1.5">
            {draft.threads.map((thread) => (
              <li
                key={`${thread.environmentId}:${thread.threadId}`}
                className="flex min-w-0 items-center gap-1.5 rounded-md bg-accent py-0.5 ps-2 pe-0.5 text-xs"
              >
                <MessagesSquareIcon className="size-3.5 shrink-0 text-muted-foreground" />
                <span className="max-w-60 truncate">{thread.title}</span>
                <Button
                  size="icon-xs"
                  variant="ghost"
                  aria-label={`Remove ${thread.title}`}
                  onClick={() =>
                    change({ ...draft, threads: draft.threads.filter((other) => other !== thread) })
                  }
                >
                  <XIcon />
                </Button>
              </li>
            ))}
          </ul>
        ) : null}
        <div className="flex items-center gap-2">
          <LinkThread
            disabled={disabled !== null}
            onPick={(thread) => {
              const linked = draft.threads.some(
                (other) =>
                  other.threadId === thread.threadId &&
                  other.environmentId === thread.environmentId,
              );
              if (!linked) change({ ...draft, threads: [...draft.threads, thread] });
              field.current?.focus();
            }}
          />
          <span className="flex-1" />
          {over > 0 ? (
            <span role="status" className="text-destructive-foreground text-xs">
              {over} too long
            </span>
          ) : null}
          <button
            type="button"
            aria-label="Send"
            disabled={!ready}
            onClick={() => void send()}
            className="flex size-8 cursor-pointer items-center justify-center rounded-full bg-foreground text-background outline-none transition-opacity focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-background disabled:cursor-default disabled:opacity-30"
          >
            <ArrowUpIcon className="size-4" />
          </button>
        </div>
      </div>
    </div>
  );
}

function LinkThread({ disabled, onPick }: { disabled: boolean; onPick: (thread: Linked) => void }) {
  return (
    <Menu>
      <MenuTrigger
        disabled={disabled}
        render={<Button size="icon-sm" variant="ghost" aria-label="Link a thread" />}
      >
        <PlusIcon />
      </MenuTrigger>
      <MenuPopup align="start" side="top" className="w-72">
        <RecentThreads onPick={onPick} />
      </MenuPopup>
    </Menu>
  );
}

function RecentThreads({ onPick }: { onPick: (thread: Linked) => void }) {
  const threads = useQuietThreadShells()
    .toSorted((a, b) => b.updatedAt.localeCompare(a.updatedAt))
    .slice(0, RECENT);
  return (
    <>
      <p className="px-2 pt-1 pb-1.5 text-muted-foreground text-xs">
        {threads.length === 0
          ? "You have no threads yet."
          : "Link a thread. They can open it if its project is shared with them."}
      </p>
      {threads.map(({ environmentId, id, title }) => (
        <MenuItem
          key={`${environmentId}:${id}`}
          onClick={() => onPick({ environmentId, threadId: id, title })}
        >
          <MessagesSquareIcon />
          <span className="truncate">{title}</span>
        </MenuItem>
      ))}
    </>
  );
}
