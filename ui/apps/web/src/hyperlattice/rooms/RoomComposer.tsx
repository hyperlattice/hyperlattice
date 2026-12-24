import {
  calledBots,
  type RoomBot,
  type RoomId,
  type RoomMessageId,
  ROOM_MAX_CHARACTERS,
} from "@t3tools/contracts";
import { ArrowUpIcon } from "lucide-react";
import { type KeyboardEvent, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";

import { Button } from "../../components/ui/button";
import { describe } from "../links";
import { Problem } from "../people/parts";
import { sayList } from "../people/sharing";
import { newRoomMessageId, theRoom } from "./rooms";

/** What you haven't sent yet stays while the app is open. */
const drafts = new Map<RoomId, string>();
/** Kept when sending fails, so that a second try can't send it twice. */
const attempts = new Map<RoomId, { id: RoomMessageId; text: string }>();

export function RoomComposer({
  room,
  name,
  bots,
  onSent,
}: {
  room: RoomId;
  name: string;
  bots: readonly RoomBot[];
  onSent: () => void;
}) {
  const [draft, setDraft] = useState(() => drafts.get(room) ?? "");
  const [problem, setProblem] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const field = useRef<HTMLTextAreaElement>(null);
  const change = (next: string) => {
    if (next === "") drafts.delete(room);
    else drafts.set(room, next);
    setDraft(next);
  };
  useEffect(() => field.current?.focus(), []);

  const text = draft.trim();
  const over = [...text].length - ROOM_MAX_CHARACTERS;
  const empty = bots.length === 0;
  const ready = text !== "" && over <= 0 && !busy && !empty;
  const called = calledBots(text, bots, null);

  const send = async () => {
    if (!ready) return;
    let attempt = attempts.get(room);
    if (attempt?.text !== text) attempt = { id: newRoomMessageId(), text };
    attempts.set(room, attempt);
    setBusy(true);
    setProblem(null);
    try {
      await theRoom.say(room, attempt.id, text);
      attempts.delete(room);
      // What was written meanwhile stays.
      if (drafts.get(room)?.trim() === text) change("");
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
  const mention = (who: string) => {
    const input = field.current;
    if (!input) return;
    const before = draft.slice(0, input.selectionStart);
    const start = `${before}${/\S$/.test(before) ? " " : ""}@${who} `;
    flushSync(() => change(start + draft.slice(input.selectionEnd).trimStart()));
    input.focus();
    input.setSelectionRange(start.length, start.length);
  };

  return (
    <div className="shrink-0 space-y-1.5 px-4 pb-4">
      <Problem>{problem}</Problem>
      <div className="rounded-2xl border border-border bg-card p-2 shadow-xs/5 transition-colors focus-within:border-ring">
        <textarea
          ref={field}
          aria-label={`Message ${name}`}
          placeholder={empty ? "Add an AI to this chat first" : `Message ${name}`}
          disabled={empty}
          rows={1}
          value={draft}
          onChange={(event) => change(event.target.value)}
          onKeyDown={onKeyDown}
          className="field-sizing-content block max-h-60 min-h-9 w-full resize-none bg-transparent px-2 py-1.5 text-sm outline-none wrap-anywhere placeholder:text-muted-foreground disabled:cursor-not-allowed"
        />
        <div className="flex items-end gap-2">
          <div className="flex min-w-0 flex-1 flex-wrap gap-1">
            {bots.length > 0
              ? [...bots.map((bot) => bot.name), ...(bots.length > 1 ? ["everyone"] : [])].map(
                  (who) => (
                    <Button
                      key={who}
                      size="xs"
                      variant="ghost"
                      aria-label={`Mention ${who}`}
                      onClick={() => mention(who)}
                    >
                      <span className="max-w-40 truncate">@{who}</span>
                    </Button>
                  ),
                )
              : null}
          </div>
          {over > 0 ? (
            <span role="status" className="self-center text-destructive-foreground text-xs">
              {over} too long
            </span>
          ) : null}
          <button
            type="button"
            aria-label="Send"
            disabled={!ready}
            onClick={() => void send()}
            className="flex size-8 shrink-0 cursor-pointer items-center justify-center rounded-full bg-foreground text-background outline-none transition-opacity focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-background disabled:cursor-default disabled:opacity-30"
          >
            <ArrowUpIcon className="size-4" />
          </button>
        </div>
      </div>
      {bots.length > 0 ? (
        <p role="status" className="px-2 text-muted-foreground text-xs">
          {called.length > 0
            ? `Goes to ${sayList(called.map((bot) => bot.name))}`
            : "Mention an AI to ask for a reply. This message stays in the group history."}
        </p>
      ) : null}
    </div>
  );
}
