import type { ScopedThreadRef } from "@t3tools/contracts";
import { useRef, useState } from "react";

import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogClose,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../../components/ui/dialog";
import { Textarea } from "../../components/ui/textarea";
import { toastManager } from "../../components/ui/toast";
import { useQuietThreadShell } from "../../state/entities";
import { useAction, useLinks } from "../links";
import { Hint, Problem } from "../people/parts";
import { shortName } from "../people/sharing";
import { usePersonOf } from "../people-state";
import { type MessageId, newMessageId, say, toPersonId } from "../talk/talks";
import { MAX_SUGGESTION, over, suggestionText } from "./message";
import { delayOf, TooLong } from "./parts";

/** Lets someone who may only watch a thread write to its owner about it. */
export function Suggest({ thread: ref }: { thread: ScopedThreadRef }) {
  const { links } = useLinks();
  const owner = usePersonOf(ref.environmentId);
  const thread = useQuietThreadShell(ref);
  const [open, setOpen] = useState(false);
  // Stays when the box is closed, until it is sent.
  const [text, setText] = useState("");
  /** Kept when sending fails, so that a second try can't send it twice. */
  const attempt = useRef<{ id: MessageId; message: string } | null>(null);
  const { busy, problem, run } = useAction();
  if (!owner || owner.you || !thread) return null;
  const short = shortName(owner.name);
  const delay = delayOf(links, owner);
  const trimmed = text.trim();
  const excess = over(trimmed, MAX_SUGGESTION);
  const ready = !busy && trimmed !== "" && excess === 0;

  const send = async () => {
    if (!ready) return;
    const message = suggestionText(ref, thread.title, text);
    const done = await run(async () => {
      if (message === null) throw new Error("This thread can't be named in a message.");
      if (attempt.current?.message !== message) attempt.current = { id: newMessageId(), message };
      await say.tell(toPersonId(owner.key), attempt.current.id, message, null);
    });
    if (!done) return;
    attempt.current = null;
    setText("");
    setOpen(false);
    toastManager.add({ type: "success", title: `Suggestion sent to ${short}` });
  };

  return (
    <>
      <Button size="sm" variant="outline" onClick={() => setOpen(true)}>
        Suggest a message
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogPopup className="max-w-md">
          <DialogHeader>
            <DialogTitle>Suggest a message</DialogTitle>
            <DialogDescription>
              <bdi>{short}</bdi> gets it under Messages and decides whether to use it.
            </DialogDescription>
          </DialogHeader>
          <form
            className="contents"
            onSubmit={(event) => {
              event.preventDefault();
              void send();
            }}
          >
            <DialogPanel className="space-y-2">
              <Textarea
                aria-label={`Suggestion for ${short}`}
                placeholder="What should the agent be told?"
                rows={4}
                aria-invalid={excess > 0 || undefined}
                disabled={busy}
                value={text}
                onChange={(event) => setText(event.currentTarget.value)}
              />
              <TooLong by={excess} />
              {delay && <Hint>{delay}</Hint>}
              <Problem>{problem}</Problem>
            </DialogPanel>
            <DialogFooter>
              <DialogClose render={<Button variant="outline" />}>Cancel</DialogClose>
              <Button type="submit" disabled={!ready}>
                {busy ? "Sending…" : "Send"}
              </Button>
            </DialogFooter>
          </form>
        </DialogPopup>
      </Dialog>
    </>
  );
}
