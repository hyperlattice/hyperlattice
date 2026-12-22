import { CheckIcon, CopyIcon } from "lucide-react";
import { type ReactNode, useId, useState } from "react";

import { Button } from "../components/ui/button";
import { Checkbox } from "../components/ui/checkbox";
import {
  Dialog,
  DialogAction,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../components/ui/dialog";
import { Input } from "../components/ui/input";
import { Switch } from "../components/ui/switch";
import { ToggleGroup, ToggleGroupItem } from "../components/ui/toggle-group";
import { useCopyToClipboard } from "../hooks/useCopyToClipboard";
import { Initial } from "./Initial";
import { daemon, useDaemon } from "./daemon";
import { nameOf, TOOL_NAMES, useAction } from "./group";
import type { Freedom, GuestMessage, Invitation, MachineId, ThreadRequest } from "./protocol";

/** What the sidebar has open on top of it. */
export type Opened =
  | { kind: "invite" }
  | { kind: "share" }
  | { kind: "unpair"; machine: MachineId }
  | { kind: "request"; request: ThreadRequest }
  | { kind: "message"; message: GuestMessage };

export function PeopleDialog({ opened, close }: { opened: Opened | null; close: () => void }) {
  return (
    <Dialog open={opened !== null} onOpenChange={(open) => !open && close()}>
      {opened ? <Content opened={opened} close={close} /> : null}
    </Dialog>
  );
}

function Content({ opened, close }: { opened: Opened; close: () => void }) {
  switch (opened.kind) {
    case "invite":
      return <Invite />;
    case "share":
      return <Share close={close} />;
    case "unpair":
      return <Unpair machine={opened.machine} close={close} />;
    case "request":
      return <Request request={opened.request} close={close} />;
    case "message":
      return <Message message={opened.message} close={close} />;
    default: {
      const _exhaustive: never = opened;
      return _exhaustive;
    }
  }
}

const Problem = ({ children }: { children: string | null }) =>
  children ? (
    <p role="alert" className="text-destructive-foreground text-sm">
      {children}
    </p>
  ) : null;

function Copyable({ label, text, big = false }: { label: string; text: string; big?: boolean }) {
  const { copyToClipboard, isCopied } = useCopyToClipboard();
  return (
    <button
      type="button"
      aria-label={`Copy ${label}`}
      onClick={() => copyToClipboard(text)}
      className="group flex w-full cursor-pointer items-center gap-3 rounded-lg border border-border/65 bg-muted/40 px-3 py-2 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
    >
      <span
        className={
          big
            ? "min-w-0 flex-1 wrap-anywhere font-mono text-lg tracking-wider"
            : "min-w-0 flex-1 truncate font-mono text-sm"
        }
      >
        {text}
      </span>
      {isCopied ? (
        <CheckIcon className="size-4 shrink-0 text-success-foreground" />
      ) : (
        <CopyIcon className="size-4 shrink-0 text-muted-foreground group-hover:text-foreground" />
      )}
    </button>
  );
}

function YourName() {
  const { settings, status } = useDaemon();
  const [name, setName] = useState(settings?.person ?? "");
  const { problem, run } = useAction();
  const field = useId();
  const save = () => {
    const person = name.trim() || null;
    if (person !== (settings?.person ?? null)) void run(() => daemon.change(() => ({ person })));
  };
  return (
    <div className="flex items-center gap-3">
      <Initial
        name={name.trim() || (status?.machine.name ?? "You")}
        className="size-14 shrink-0 rounded-2xl"
      />
      <div className="min-w-0 flex-1 space-y-1.5">
        <label htmlFor={field} className="font-medium text-sm">
          Your name
        </label>
        <Input
          id={field}
          value={name}
          maxLength={40}
          placeholder="What others call you"
          onChange={(event) => setName(event.currentTarget.value)}
          onBlur={save}
          onKeyDown={(event) => event.key === "Enter" && save()}
        />
        <Problem>{problem}</Problem>
      </div>
    </div>
  );
}

function Invite() {
  const [side, setSide] = useState<"invite" | "join">("invite");
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>Add people and devices</DialogTitle>
        <DialogDescription>
          Connect a friend's computer, or another one of yours. Nothing is shared until you choose
          projects.
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        <YourName />
        <ToggleGroup
          variant="segmented"
          aria-label="Which side are you on?"
          value={[side]}
          onValueChange={([next]) => {
            if (next === "invite" || next === "join") setSide(next);
          }}
          className="w-full"
        >
          <ToggleGroupItem value="invite" className="flex-1">
            Invite someone
          </ToggleGroupItem>
          <ToggleGroupItem value="join" className="flex-1">
            I have a code
          </ToggleGroupItem>
        </ToggleGroup>
        {side === "invite" ? <InviteSide /> : <JoinSide />}
      </DialogPanel>
    </DialogPopup>
  );
}

function InviteSide() {
  const [invitation, setInvitation] = useState<Invitation | null>(null);
  const { busy, problem, run } = useAction();
  const create = () => void run(async () => setInvitation(await daemon.invite()));
  if (!invitation) {
    return (
      <div className="space-y-3">
        <p className="text-muted-foreground text-sm">
          You get a code that works once. Both computers need to be on the same Tailscale network,
          or reach each other over SSH. Creating a code lets paired devices connect to this one.
        </p>
        <Problem>{problem}</Problem>
        <Button className="w-full" disabled={busy} onClick={create}>
          Create a code
        </Button>
      </div>
    );
  }
  const until = new Date(invitation.expires_at).toLocaleTimeString([], { timeStyle: "short" });
  return (
    <div className="space-y-3">
      <p className="text-muted-foreground text-sm">
        On the other computer, press + next to People, choose “I have a code”, and enter these. The
        code works once, until {until}. Only send it to that person.
      </p>
      <Copyable label="the code" text={invitation.code} big />
      {invitation.addresses.map((address) => (
        <Copyable key={address} label="the address" text={address} />
      ))}
      {invitation.addresses.length === 0 ? (
        <p className="text-sm text-warning-foreground">
          No Tailscale address was found here. The other computer can use ssh://you@this-computer.
        </p>
      ) : null}
    </div>
  );
}

function JoinSide() {
  const [address, setAddress] = useState("");
  const [code, setCode] = useState("");
  const [joined, setJoined] = useState<string | null>(null);
  const { busy, problem, run } = useAction();
  if (joined) {
    return (
      <div className="flex items-center gap-3">
        <Initial name={joined} className="size-10 rounded-xl" />
        <p className="text-sm">
          You and <b className="font-medium">{joined}</b> are connected. Now choose which projects
          to share, from the menu next to People.
        </p>
      </div>
    );
  }
  return (
    <form
      className="space-y-3"
      onSubmit={(event) => {
        event.preventDefault();
        void run(async () => setJoined(nameOf(await daemon.join(address.trim(), code.trim()))));
      }}
    >
      <Input
        aria-label="Address"
        placeholder="Address, or ssh://user@computer"
        value={address}
        onChange={(event) => setAddress(event.currentTarget.value)}
      />
      <Input
        aria-label="Code"
        placeholder="Code"
        autoComplete="off"
        value={code}
        onChange={(event) => setCode(event.currentTarget.value)}
      />
      <Problem>{problem}</Problem>
      <Button type="submit" className="w-full" disabled={busy || !address.trim() || !code.trim()}>
        Connect
      </Button>
    </form>
  );
}

function Share({ close }: { close: () => void }) {
  const { worktrees, settings, status } = useDaemon();
  const [search, setSearch] = useState("");
  const { busy, problem, run } = useAction();
  const here = [...worktrees.values()].filter((tree) => tree.machine === status?.machine.id);
  const looked = search.trim().toLowerCase();
  const shown = here
    .filter((tree) =>
      `${tree.repo.name} ${tree.branch} ${tree.path}`.toLowerCase().includes(looked),
    )
    .sort(
      (a, b) =>
        a.repo.name.localeCompare(b.repo.name) || (a.path ?? "").localeCompare(b.path ?? ""),
    );
  return (
    <DialogPopup className="max-w-xl">
      <DialogHeader>
        <DialogTitle>Choose what to share</DialogTitle>
        <DialogDescription>
          Everyone you're connected with can see a shared project's threads and changes as they
          happen, and can ask to start threads in it. You allow each one. Chats stay private until
          you open them.
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        {here.length > 8 ? (
          <Input
            type="search"
            aria-label="Search projects"
            placeholder="Search projects"
            value={search}
            onChange={(event) => setSearch(event.currentTarget.value)}
          />
        ) : null}
        <ul className="divide-y divide-border/65">
          {shown.map((tree) => {
            const level = settings?.sharing[tree.id] ?? "off";
            const toggle = (on: boolean) =>
              void run(() =>
                daemon.change(({ sharing }) => ({
                  sharing: { ...sharing, [tree.id]: on ? "org" : "off" },
                })),
              );
            return (
              <li key={tree.id}>
                <label className="flex cursor-pointer items-center gap-3 py-2.5">
                  <span className="min-w-0 flex-1">
                    <span className="flex items-baseline gap-2">
                      <span className="truncate font-medium text-sm">{tree.repo.name}</span>
                      <span className="truncate text-muted-foreground text-xs">{tree.branch}</span>
                    </span>
                    <span className="block truncate text-muted-foreground text-xs">
                      {tree.path}
                      {level === "loop" ? " · only with its loops" : ""}
                    </span>
                  </span>
                  <Switch
                    checked={level !== "off"}
                    disabled={busy || !settings}
                    onCheckedChange={toggle}
                  />
                </label>
              </li>
            );
          })}
        </ul>
        {shown.length === 0 ? (
          <p className="text-muted-foreground text-sm">
            {looked ? "No project matches." : "Projects appear here once an agent has used them."}
          </p>
        ) : null}
        <p className="text-muted-foreground text-xs">
          Files that Git ignores, and names that look like secrets, are never shared. Text that
          looks like a key is removed, but this doesn't catch everything.
        </p>
        <Problem>{problem}</Problem>
      </DialogPanel>
      <DialogFooter>
        <DialogAction onClick={close}>Done</DialogAction>
      </DialogFooter>
    </DialogPopup>
  );
}

function Unpair({ machine, close }: { machine: MachineId; close: () => void }) {
  const { machines } = useDaemon();
  const { busy, problem, run } = useAction();
  const name = machines.get(machine)?.name ?? "this device";
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>Disconnect {name}?</DialogTitle>
        <DialogDescription>
          It can no longer see anything here, and you can't see it. You need a new code to connect
          again.
        </DialogDescription>
        <Problem>{problem}</Problem>
      </DialogHeader>
      <DialogFooter>
        <Button variant="outline" onClick={close}>
          Cancel
        </Button>
        <Button
          variant="destructive"
          disabled={busy}
          onClick={() => void run(() => daemon.unpair(machine)).then((done) => done && close())}
        >
          Disconnect
        </Button>
      </DialogFooter>
    </DialogPopup>
  );
}

const MAY = {
  read: "It can read this project, but can't change files.",
  edit: "It can change files in this project and use what your own agent settings allow.",
  full: "It can do anything you can do on this computer.",
} satisfies Record<Freedom, string>;

function Request({ request, close }: { request: ThreadRequest; close: () => void }) {
  const { machines, worktrees, status } = useDaemon();
  const { thread } = request;
  const tree = worktrees.get(thread.worktree);
  const model = thread.model ? ` (${thread.model})` : "";
  return (
    <Answer
      from={request}
      title={`${request.name} wants to start a thread`}
      detail={`${TOOL_NAMES[thread.agent]}${model} would work in ${tree?.repo.name ?? "a project"}${
        tree?.branch ? ` on ${tree.branch}` : ""
      }, on ${status?.machine.name ?? "this computer"} and with your account.`}
      text={thread.text}
      notes={[MAY[thread.freedom], "Everyone who can see this project can open the thread."]}
      device={machines.get(request.machine)?.name ?? "their device"}
      allow="Start it"
      answer={(approve) => daemon.answer(thread.id, approve)}
      close={close}
    />
  );
}

function Message({ message, close }: { message: GuestMessage; close: () => void }) {
  const { machines, threads } = useDaemon();
  return (
    <Answer
      from={message}
      title={`${message.name} wrote to your agent`}
      detail={`In “${threads.get(message.thread)?.title ?? "a thread"}”. Your agent gets it once you allow it.`}
      text={message.text}
      notes={[]}
      device={machines.get(message.machine)?.name ?? "their device"}
      allow="Send to the agent"
      answer={(approve) => daemon.admit(message.id, approve)}
      close={close}
    />
  );
}

/** Shows what someone else wants to happen here. Their words are only ever plain text. */
function Answer({
  from,
  title,
  detail,
  text,
  notes,
  device,
  allow,
  answer,
  close,
}: {
  from: { name: string; machine: MachineId };
  title: string;
  detail: string;
  text: string;
  notes: readonly string[];
  device: string;
  allow: string;
  answer: (approve: boolean) => Promise<void>;
  close: () => void;
}) {
  const [always, setAlways] = useState(false);
  const { busy, problem, run } = useAction();
  const reply = (approve: boolean) =>
    void run(async () => {
      await answer(approve);
      if (approve && always) {
        await daemon.change(({ welcome }) => ({
          welcome: [...new Set([...welcome, from.machine])],
        }));
      }
    }).then((done) => done && close());
  const list: ReactNode = notes.map((note) => <li key={note}>{note}</li>);
  return (
    <DialogPopup className="max-w-lg">
      <DialogHeader>
        <div className="flex items-center gap-3 pe-8">
          <Initial name={from.name} className="size-11 shrink-0 rounded-xl" />
          <DialogTitle className="text-lg">{title}</DialogTitle>
        </div>
        <DialogDescription>{detail}</DialogDescription>
      </DialogHeader>
      <DialogPanel>
        <p className="max-h-72 overflow-y-auto whitespace-pre-wrap wrap-anywhere rounded-lg border border-border/65 bg-muted/40 p-3 text-sm">
          {text}
        </p>
        <ul className="list-disc space-y-1 ps-4 text-muted-foreground text-sm empty:hidden">
          {list}
        </ul>
        <label className="flex cursor-pointer items-start gap-2 text-sm">
          <Checkbox className="mt-0.5" checked={always} onCheckedChange={setAlways} />
          <span>
            Don't ask again for {device}
            <span className="block text-muted-foreground text-xs">
              It can then start threads and write in open chats here right away.
            </span>
          </span>
        </label>
        <Problem>{problem}</Problem>
      </DialogPanel>
      <DialogFooter>
        <Button variant="outline" disabled={busy} onClick={() => reply(false)}>
          Decline
        </Button>
        <Button disabled={busy} onClick={() => reply(true)}>
          {allow}
        </Button>
      </DialogFooter>
    </DialogPopup>
  );
}
