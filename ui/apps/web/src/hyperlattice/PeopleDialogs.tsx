import { CheckIcon, CopyIcon, MonitorSmartphoneIcon, UsersIcon } from "lucide-react";
import { type ReactNode, useEffect, useId, useState } from "react";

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
import { useProjects } from "../state/entities";
import { usePrimaryEnvironmentId } from "../state/environments";
import { Initial } from "./Initial";
import {
  type Access,
  device,
  type Invite,
  type LinkedDevice,
  type Offer,
  useAction,
  useLinks,
} from "./links";

/** What the sidebar has open on top of it. */
export type Opened =
  | { kind: "add" }
  | { kind: "join"; link: string }
  | { kind: "share" }
  | { kind: "unlink"; link: LinkedDevice };

type Navigation = { open: (opened: Opened) => void; close: () => void };

export function PeopleDialog({ opened, ...navigation }: { opened: Opened | null } & Navigation) {
  return (
    <Dialog open={opened !== null} onOpenChange={(open) => !open && navigation.close()}>
      {opened ? <Content opened={opened} {...navigation} /> : null}
    </Dialog>
  );
}

function Content({ opened, open, close }: { opened: Opened } & Navigation) {
  switch (opened.kind) {
    case "add":
      return <Add link={null} open={open} close={close} />;
    case "join":
      return <Add key={opened.link} link={opened.link} open={open} close={close} />;
    case "share":
      return <Share close={close} />;
    case "unlink":
      return <Unlink link={opened.link} close={close} />;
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

const Hint = ({ children }: { children: ReactNode }) => (
  <p className="text-muted-foreground text-sm">{children}</p>
);

function YourName() {
  const { links } = useLinks();
  const [name, setName] = useState(links?.person.name ?? "");
  const { problem, run } = useAction();
  const field = useId();
  const save = () => {
    if (name.trim() !== links?.person.name) void run(() => device.introduce(name.trim()));
  };
  return (
    <div className="flex items-center gap-3">
      <Initial name={name.trim() || "?"} className="size-14 shrink-0 rounded-2xl" />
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

function Add({ link, open, close }: { link: string | null } & Navigation) {
  const [side, setSide] = useState<"invite" | "join">(link === null ? "invite" : "join");
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>Add people and devices</DialogTitle>
        <DialogDescription>
          Connect with one link. It works between any two networks and lasts until either of you
          disconnects.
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
            Create a link
          </ToggleGroupItem>
          <ToggleGroupItem value="join" className="flex-1">
            I have a link
          </ToggleGroupItem>
        </ToggleGroup>
        {side === "invite" ? (
          <InviteSide share={() => open({ kind: "share" })} />
        ) : (
          <JoinSide given={link ?? ""} close={close} />
        )}
      </DialogPanel>
    </DialogPopup>
  );
}

const WHO = [
  {
    gives: "guest",
    Icon: UsersIcon,
    title: "Someone else",
    detail:
      "They see the projects you share, and can start and continue threads there with your Claude Code and Codex, on your usage. Those agents may edit the project without asking. Most other actions wait for you, but an agent can read other files on this computer, so only invite people you trust.",
  },
  {
    gives: "owner",
    Icon: MonitorSmartphoneIcon,
    title: "My own device",
    detail:
      "Each device can do everything on the other, including commands and files. Only for computers that are yours.",
  },
] satisfies { gives: Access; Icon: typeof UsersIcon; title: string; detail: string }[];

function InviteSide({ share }: { share: () => void }) {
  const { links } = useLinks();
  const [invite, setInvite] = useState<Invite | null>(null);
  const { busy, problem, run } = useAction();
  const shared = links?.shared_projects.length ?? 0;

  if (invite?.link) {
    return (
      <div className="space-y-3">
        <Hint>
          {invite.access === "owner"
            ? "Open this link on your other device, with Hyperlattice installed. Send it to nobody else: it gives full control of this computer."
            : "Send this link to them. They open it with Hyperlattice installed, or paste it under “I have a link”."}
        </Hint>
        <CopyLink link={invite.link} />
        <Hint>
          It works once, until{" "}
          {new Date(invite.expires_at).toLocaleString([], {
            weekday: "short",
            hour: "numeric",
            minute: "2-digit",
          })}
          . Keep this computer on until then.
        </Hint>
        {invite.access === "guest" ? (
          <p className="text-sm">
            {shared === 0
              ? "You share no projects yet, so they will see nothing. "
              : `They will see ${shared === 1 ? "the project" : `the ${shared} projects`} you share. `}
            <button
              type="button"
              className="cursor-pointer font-medium underline underline-offset-2"
              onClick={share}
            >
              Choose shared projects
            </button>
          </p>
        ) : null}
      </div>
    );
  }
  return (
    <div className="space-y-3">
      <ul className="space-y-2">
        {WHO.map(({ gives, Icon, title, detail }) => (
          <li key={gives}>
            <button
              type="button"
              disabled={busy}
              onClick={() => void run(async () => setInvite(await device.invite(gives)))}
              className="flex w-full cursor-pointer gap-3 rounded-lg border border-border/65 p-3 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-default disabled:opacity-60"
            >
              <Icon className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
              <span className="space-y-0.5">
                <span className="block font-medium text-sm">{title}</span>
                <span className="block text-muted-foreground text-xs">{detail}</span>
              </span>
            </button>
          </li>
        ))}
      </ul>
      <p className="text-muted-foreground text-xs">
        A link takes this computer online. Devices find each other through the public iroh relays,
        which can't read what they send. For someone without the app, open a thread and choose “Share
        with guest” in its menu.
      </p>
      <Problem>{problem}</Problem>
      {links && links.invites.length > 0 ? (
        <ul className="divide-y divide-border/65 border-border/65 border-t">
          {links.invites.map((open) => (
            <li key={open.id} className="flex items-center gap-2 py-2 text-sm">
              <span className="min-w-0 flex-1 truncate">
                Open link for {open.access === "owner" ? "your own device" : "someone else"}
              </span>
              <Button
                size="sm"
                variant="outline"
                disabled={busy}
                onClick={() => void run(() => device.withdraw(open.id))}
              >
                Withdraw
              </Button>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

function CopyLink({ link }: { link: string }) {
  const { copyToClipboard, isCopied } = useCopyToClipboard();
  return (
    <button
      type="button"
      aria-label="Copy the link"
      onClick={() => copyToClipboard(link)}
      className="group flex w-full cursor-pointer items-center gap-3 rounded-lg border border-border/65 bg-muted/40 px-3 py-2 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
    >
      <span className="min-w-0 flex-1 truncate font-mono text-sm">{link}</span>
      {isCopied ? (
        <CheckIcon className="size-4 shrink-0 text-success-foreground" />
      ) : (
        <CopyIcon className="size-4 shrink-0 text-muted-foreground group-hover:text-foreground" />
      )}
    </button>
  );
}

function JoinSide({ given, close }: { given: string; close: () => void }) {
  const [link, setLink] = useState(given);
  const [offer, setOffer] = useState<Offer | null>(null);
  const [unreadable, setUnreadable] = useState(false);
  const [mutual, setMutual] = useState(false);
  const { busy, problem, run } = useAction();

  useEffect(() => {
    let current = true;
    setOffer(null);
    setUnreadable(false);
    if (link.trim() === "") return;
    device.read(link.trim()).then(
      (read) => current && setOffer(read),
      () => current && setUnreadable(true),
    );
    return () => {
      current = false;
    };
  }, [link]);

  return (
    <form
      className="space-y-3"
      onSubmit={(event) => {
        event.preventDefault();
        void run(() => device.accept(link.trim(), mutual ? "guest" : "none")).then(
          (done) => done && close(),
        );
      }}
    >
      <Input
        aria-label="Link"
        placeholder="hyperlattice://join/…"
        autoComplete="off"
        value={link}
        onChange={(event) => setLink(event.currentTarget.value)}
      />
      {unreadable ? <Problem>This is not an invitation link.</Problem> : null}
      {offer ? (
        <>
          <div className="flex items-center gap-3">
            <Initial name={offer.person} className="size-10 shrink-0 rounded-xl" />
            <p className="min-w-0 text-sm">
              <b className="font-medium">{offer.person}</b> invites you to{" "}
              <b className="font-medium">{offer.device}</b>.
            </p>
          </div>
          {offer.access === "owner" ? (
            <p className="rounded-lg bg-warning/10 p-3 text-sm">
              This link is for your own second device. Whoever made it gets full control of this
              computer: its files, commands and agents. Only connect if you made the link yourself.
            </p>
          ) : (
            <label className="flex cursor-pointer items-start gap-2 text-sm">
              <Checkbox className="mt-0.5" checked={mutual} onCheckedChange={setMutual} />
              <span>
                Also let them use this device
                <span className="block text-muted-foreground text-xs">
                  Only the projects you share, with your agents and your usage.
                </span>
              </span>
            </label>
          )}
        </>
      ) : null}
      <Problem>{problem}</Problem>
      <Button type="submit" className="w-full" disabled={busy || !offer}>
        {busy ? "Connecting…" : offer?.access === "owner" ? "This is my link, connect" : "Connect"}
      </Button>
    </form>
  );
}

function Share({ close }: { close: () => void }) {
  const { links } = useLinks();
  const primary = usePrimaryEnvironmentId();
  const [search, setSearch] = useState("");
  const { busy, problem, run } = useAction();
  const projects = useProjects().filter(({ environmentId }) => environmentId === primary);
  const looked = search.trim().toLowerCase();
  const shown = projects
    .filter((project) => `${project.title} ${project.workspaceRoot}`.toLowerCase().includes(looked))
    .toSorted((a, b) => a.title.localeCompare(b.title));
  const shared = links?.shared_projects ?? [];
  return (
    <DialogPopup className="max-w-xl">
      <DialogHeader>
        <DialogTitle>Choose shared projects</DialogTitle>
        <DialogDescription>
          Everyone you connected with as someone else sees these projects with all their threads,
          and can start and continue threads in them. Your own devices see everything anyway.
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        {projects.length > 8 ? (
          <Input
            type="search"
            aria-label="Search projects"
            placeholder="Search projects"
            value={search}
            onChange={(event) => setSearch(event.currentTarget.value)}
          />
        ) : null}
        <ul className="divide-y divide-border/65">
          {shown.map((project) => (
            <li key={project.id}>
              <label className="flex cursor-pointer items-center gap-3 py-2.5">
                <span className="min-w-0 flex-1">
                  <span className="block truncate font-medium text-sm">{project.title}</span>
                  <span className="block truncate text-muted-foreground text-xs">
                    {project.workspaceRoot}
                  </span>
                </span>
                <Switch
                  checked={shared.includes(project.id)}
                  disabled={busy}
                  onCheckedChange={(on) =>
                    void run(() =>
                      device.share(
                        on
                          ? [...shared, project.id]
                          : shared.filter((id) => id !== project.id),
                      ),
                    )
                  }
                />
              </label>
            </li>
          ))}
        </ul>
        {shown.length === 0 ? (
          <Hint>{looked ? "No project matches." : "Add a project first."}</Hint>
        ) : null}
        <p className="text-muted-foreground text-xs">
          They see what your threads say and do, which can include text from any file an agent read.
          Don't share a project whose threads contain secrets.
        </p>
        <Problem>{problem}</Problem>
      </DialogPanel>
      <DialogFooter>
        <DialogAction onClick={close}>Done</DialogAction>
      </DialogFooter>
    </DialogPopup>
  );
}

function Unlink({ link, close }: { link: LinkedDevice; close: () => void }) {
  const { busy, problem, run } = useAction();
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>Disconnect {link.name}?</DialogTitle>
        <DialogDescription>
          Neither device can use the other any more. Threads stay where they are. You need a new
          link to connect again.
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
          onClick={() => void run(() => device.unlink(link.id)).then((done) => done && close())}
        >
          Disconnect
        </Button>
      </DialogFooter>
    </DialogPopup>
  );
}
