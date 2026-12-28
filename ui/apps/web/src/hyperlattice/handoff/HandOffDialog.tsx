import { useAtomValue } from "@effect/atom-react";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import type { ScopedThreadRef } from "@t3tools/contracts";
import { useEffect, useId, useRef, useState } from "react";

import { DialogWindow } from "../../components/DialogWindow";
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
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { Switch } from "../../components/ui/switch";
import { Textarea } from "../../components/ui/textarea";
import { toastManager } from "../../components/ui/toast";
import { readThreadShell } from "../../state/entities";
import { describe, device, useAction, useLinks } from "../links";
import { Hint, Problem } from "../people/parts";
import { sharesName, shortName } from "../people/sharing";
import { type Person, usePeople } from "../people-state";
import { type MessageId, newMessageId, say, toPersonId } from "../talk/talks";
import { mayBeShown, maySee } from "./access";
import { briefOf } from "./brief";
import { readFacts } from "./facts";
import { handOffDialog } from "./menu";
import { handoffText, MAX_BRIEF, MAX_NOTE } from "./message";

/** Mount it once. */
export function HandOffDialogHost() {
  const request = useAtomValue(handOffDialog.atom);
  if (request === null) return null;
  const close = () => handOffDialog.close(request);
  return (
    <DialogWindow key={request.id} onWindowClosed={close}>
      <HandOffDialog threadRef={request.threadRef} close={close} />
    </DialogWindow>
  );
}

function HandOffDialog({ threadRef, close }: { threadRef: ScopedThreadRef; close: () => void }) {
  // As it was when this opened: the brief describes that moment.
  const [thread] = useState(() => readThreadShell(threadRef));
  if (!thread) return null;
  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <Content thread={thread} close={close} />
    </Dialog>
  );
}

const labelOf = (person: Person, people: readonly Person[]) =>
  sharesName(person, people)
    ? `${person.name} (${person.devices.map(({ name }) => name).join(", ")})`
    : person.name;

function Content({ thread, close }: { thread: EnvironmentThreadShell; close: () => void }) {
  const { links } = useLinks();
  const people = usePeople().filter(({ you }) => !you);
  // A device unlinking while the brief is open must never redirect it to another person.
  const [picked, setPicked] = useState<string | null>(() =>
    people.length === 1 ? people[0]!.key : null,
  );
  const [brief, setBrief] = useState<string | null>(null);
  const [note, setNote] = useState("");
  const [show, setShow] = useState(false);
  const [sent, setSent] = useState(false);
  /** Kept when sending fails, so that a second try can't send it twice. */
  const attempt = useRef<{ id: MessageId; key: string } | null>(null);
  const { busy, problem, run } = useAction();
  const whoId = useId();
  const briefId = useId();
  const noteId = useId();

  useEffect(() => {
    let current = true;
    void readFacts(thread)
      .then(briefOf)
      // They can still write one themselves.
      .catch(() => "")
      .then((made) => current && setBrief(made));
    return () => {
      current = false;
    };
  }, [thread]);

  const person = people.find(({ key }) => key === picked);
  const visible = person !== undefined && maySee(links, person.key, thread);
  const devices = person && !visible ? mayBeShown(links, person.key, thread.projectId) : [];
  const showing = show && devices.length > 0;
  const short = person ? shortName(person.name) : "";
  const items = people.map((entry) => ({ value: entry.key, label: labelOf(entry, people) }));
  const fixed = busy || sent;

  const send = async () => {
    if (busy || !person || brief === null || !`${note}${brief}`.trim()) return;
    const ref = { environmentId: thread.environmentId, threadId: thread.id };
    const text = handoffText({ note, brief, thread: visible || showing ? ref : null });
    const done = await run(async () => {
      if (!sent) {
        const key = `${person.key}\n${text}`;
        if (attempt.current?.key !== key) attempt.current = { id: newMessageId(), key };
        await say.tell(toPersonId(person.key), attempt.current.id, text, null);
        setSent(true);
      }
      if (!showing) return;
      const to = devices.map(({ id }) => id);
      await device.shareThread(to, thread.projectId, thread.id, true).catch((error: unknown) => {
        const why = describe(error);
        throw new Error(`It was sent, but ${short} can't open the thread yet. ${why}`);
      });
    });
    if (!done) return;
    toastManager.add({
      type: "success",
      title: `Handed off to ${short}`,
      ...(person.devices.some(({ online }) => online)
        ? {}
        : { description: "They get it when they are online." }),
    });
    close();
  };

  return (
    <DialogPopup className="max-w-xl">
      <DialogHeader>
        <DialogTitle>Hand off this thread</DialogTitle>
        <DialogDescription>
          <bdi className="line-clamp-2 wrap-anywhere">{thread.title}</bdi>
        </DialogDescription>
      </DialogHeader>
      <form
        className="contents"
        onSubmit={(event) => {
          event.preventDefault();
          void send();
        }}
      >
        <DialogPanel className="space-y-4">
          {people.length === 0 ? (
            <Hint>{links ? "You are connected with nobody." : "Looking for people…"}</Hint>
          ) : (
            <div className="space-y-1.5">
              <span id={whoId} className="font-medium text-sm">
                To
              </span>
              <Select
                value={person?.key ?? null}
                items={items}
                disabled={fixed}
                onValueChange={(next) => {
                  setPicked(next);
                  // What was agreed to for one person says nothing about another.
                  setShow(false);
                }}
              >
                <SelectTrigger className="w-full min-w-0" aria-labelledby={whoId}>
                  <SelectValue placeholder="Choose who" />
                </SelectTrigger>
                <SelectPopup>
                  {items.map(({ value, label }) => (
                    <SelectItem key={value} value={value}>
                      <bdi>{label}</bdi>
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            </div>
          )}
          <div className="space-y-1.5">
            <label htmlFor={noteId} className="font-medium text-sm">
              Note
            </label>
            <Textarea
              id={noteId}
              rows={2}
              maxLength={MAX_NOTE}
              disabled={fixed}
              placeholder="What should they do next?"
              value={note}
              onChange={(event) => setNote(event.currentTarget.value)}
            />
          </div>
          <div className="space-y-1.5">
            <label htmlFor={briefId} className="font-medium text-sm">
              Brief
            </label>
            {brief === null ? (
              <p role="status" className="py-6 text-center text-muted-foreground text-sm">
                Reading the thread…
              </p>
            ) : (
              <Textarea
                id={briefId}
                rows={8}
                maxLength={MAX_BRIEF}
                disabled={fixed}
                value={brief}
                onChange={(event) => setBrief(event.currentTarget.value)}
              />
            )}
            <p className="text-muted-foreground text-xs">
              Nothing is blacked out. Take out keys, passwords and anything private before you send
              it.
            </p>
          </div>
          {!person ? null : visible ? (
            <Hint>
              <bdi>{short}</bdi> can already open this thread, so a link to it goes along.
            </Hint>
          ) : devices.length > 0 ? (
            <label className="flex cursor-pointer items-center gap-3">
              <span className="min-w-0 flex-1">
                <span className="block font-medium text-sm wrap-anywhere">
                  Also let <bdi>{short}</bdi> open this thread
                </span>
                <span className="block text-muted-foreground text-xs">
                  They can read all of it, with anything secret in it.
                </span>
              </span>
              <Switch checked={show} disabled={fixed} onCheckedChange={setShow} />
            </label>
          ) : (
            <Hint>
              <bdi>{short}</bdi> can't open this thread, because you don't share its project with
              them. They only get what is written here.
            </Hint>
          )}
          {links?.paused ? (
            <Hint>Sharing is paused, so this waits until you resume it.</Hint>
          ) : null}
          <Problem>{problem}</Problem>
        </DialogPanel>
        <DialogFooter>
          <DialogClose render={<Button variant="outline" />}>
            {sent ? "Close" : "Cancel"}
          </DialogClose>
          <Button
            type="submit"
            disabled={busy || !person || brief === null || `${note}${brief}`.trim() === ""}
          >
            {busy ? "Sending…" : sent ? "Try again" : "Send"}
          </Button>
        </DialogFooter>
      </form>
    </DialogPopup>
  );
}
