import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import type { ScopedThreadRef } from "@t3tools/contracts";
import { useEffect, useId, useRef, useState } from "react";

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
import { Hint, Problem, TextButton } from "../people/parts";
import { sharesName, shortName } from "../people/sharing";
import { type Person, usePeople } from "../people-state";
import { newMessageId, say, toPersonId } from "../talk/talks";
import { mayBeShown, maySee } from "./access";
import { briefOf } from "./brief";
import { readFacts } from "./facts";
import { handoffText, MAX_BRIEF, MAX_NOTE, over } from "./message";
import { delayOf, TooLong } from "./parts";
import { type Draft, forget, keep, unsentFor } from "./unsent";

export function HandOff({ threadRef, close }: { threadRef: ScopedThreadRef; close: () => void }) {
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
  const [draft, setDraft] = useState<Draft>(
    () =>
      unsentFor(thread.id) ?? {
        thread: thread.id,
        // A device unlinking while the brief is open must never redirect it to another person.
        to: people.length === 1 ? people[0]!.key : null,
        note: "",
        brief: null,
        attempt: null,
      },
  );
  const [made, setMade] = useState<string | null>(null);
  const [earlier, setEarlier] = useState(draft.brief !== null);
  const [show, setShow] = useState(false);
  const [sent, setSent] = useState(false);
  const { busy, problem, run } = useAction();
  const mounted = useRef(true);
  const whoId = useId();
  const briefId = useId();
  const noteId = useId();
  const warningId = useId();

  const { note } = draft;
  const brief = draft.brief ?? made;
  const reading = brief === null;
  const change = (next: Partial<Draft>) => {
    const changed = { ...draft, ...next };
    keep(changed);
    setDraft(changed);
  };

  useEffect(() => {
    if (!reading) return;
    let current = true;
    void readFacts(thread)
      .then(briefOf)
      // They can still write one themselves.
      .catch(() => "")
      .then((next) => current && setMade(next));
    return () => {
      current = false;
    };
  }, [thread, reading]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const person = people.find(({ key }) => key === draft.to);
  const visible = person !== undefined && maySee(links, person.key, thread);
  const devices = person && !visible ? mayBeShown(links, person.key, thread.projectId) : [];
  const showing = show && devices.length > 0;
  const short = person ? shortName(person.name) : "";
  const delay = delayOf(links, person);
  const items = people.map((entry) => ({ value: entry.key, label: labelOf(entry, people) }));
  const fixed = busy || sent;
  const trimmedNote = note.trim();
  const trimmedBrief = brief?.trim() ?? "";
  const noteOver = over(trimmedNote, MAX_NOTE);
  const briefOver = over(trimmedBrief, MAX_BRIEF);
  const ready =
    !busy &&
    !reading &&
    person !== undefined &&
    (trimmedNote !== "" || trimmedBrief !== "") &&
    noteOver === 0 &&
    briefOver === 0;

  const deliver = async (to: string, written: string) => {
    if (!sent) {
      const ref = { environmentId: thread.environmentId, threadId: thread.id };
      const text = handoffText({ note, brief: written, thread: visible || showing ? ref : null });
      const key = `${to}\n${text}`;
      const attempt = draft.attempt?.key === key ? draft.attempt : { id: newMessageId(), key };
      change({ brief: written, attempt });
      await say.tell(toPersonId(to), attempt.id, text, null);
      forget(thread.id);
      setSent(true);
    }
    if (!showing) return;
    const shown = devices.map(({ id }) => id);
    await device.shareThread(shown, thread.projectId, thread.id, true).catch((error: unknown) => {
      const why = describe(error);
      throw new Error(`It was sent, but ${short} can't open the thread yet. ${why}`);
    });
  };

  const send = async () => {
    if (!ready || !person || brief === null) return;
    const done = await run(() =>
      deliver(person.key, brief).catch((error: unknown) => {
        // The dialog may be closed by now, and then nothing else would say so.
        if (!mounted.current) {
          toastManager.add({
            type: "error",
            title: `Problem with your handoff to ${short}`,
            description: describe(error),
          });
        }
        throw error;
      }),
    );
    if (!done) return;
    toastManager.add({
      type: "success",
      title: `Handed off to ${short}`,
      ...(delay ? { description: delay } : {}),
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
                  change({ to: next });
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
              aria-invalid={noteOver > 0 || undefined}
              rows={2}
              disabled={fixed}
              placeholder="What should they do next?"
              value={note}
              onChange={(event) => change({ note: event.currentTarget.value })}
            />
            <TooLong by={noteOver} />
          </div>
          <div className="space-y-1.5">
            <label htmlFor={briefId} className="font-medium text-sm">
              Brief
            </label>
            {/* There from the start, so that nothing moves once the thread is read. */}
            <Textarea
              id={briefId}
              aria-invalid={briefOver > 0 || undefined}
              rows={8}
              aria-describedby={warningId}
              disabled={fixed || reading}
              placeholder={reading ? "Reading the thread…" : "What do they need to know?"}
              value={brief ?? ""}
              onChange={(event) => change({ brief: event.currentTarget.value })}
            />
            <TooLong by={briefOver} />
            {earlier && !fixed ? (
              <Hint>
                You wrote this before.{" "}
                <TextButton
                  onClick={() => {
                    setEarlier(false);
                    change({ brief: null });
                  }}
                >
                  Read the thread again
                </TextButton>
              </Hint>
            ) : null}
            <p id={warningId} className="text-muted-foreground text-xs">
              Nothing is blacked out. Take out keys, passwords and anything private before you send
              it.
            </p>
            <span role="status" className="sr-only">
              {reading ? "Reading the thread…" : ""}
            </span>
          </div>
          {!person ? null : visible ? (
            <Hint>
              <bdi className="wrap-anywhere">{short}</bdi> can already open this thread, so a link
              to it goes along.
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
              <bdi className="wrap-anywhere">{short}</bdi> can't open this thread, because you don't
              share its project with them. They only get what is written here.
            </Hint>
          )}
          {delay ? <Hint>{delay}</Hint> : null}
          <Problem>{problem}</Problem>
        </DialogPanel>
        <DialogFooter>
          {/* Only this drops what was written. Closing in any other way may be an accident. */}
          <DialogClose onClick={() => forget(thread.id)} render={<Button variant="outline" />}>
            {sent ? "Close" : "Cancel"}
          </DialogClose>
          <Button type="submit" disabled={!ready}>
            {busy ? "Sending…" : sent ? "Try again" : "Send"}
          </Button>
        </DialogFooter>
      </form>
    </DialogPopup>
  );
}
