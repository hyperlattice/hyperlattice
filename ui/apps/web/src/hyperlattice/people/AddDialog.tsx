import { CheckIcon, CopyIcon, MonitorSmartphoneIcon, UsersIcon } from "lucide-react";
import { type ReactNode, useEffect, useId, useState } from "react";

import { Button } from "../../components/ui/button";
import { Checkbox } from "../../components/ui/checkbox";
import {
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../../components/ui/dialog";
import { Input } from "../../components/ui/input";
import { Radio, RadioGroup } from "../../components/ui/radio-group";
import { ToggleGroup, ToggleGroupItem } from "../../components/ui/toggle-group";
import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import { cn } from "../../lib/utils";
import { Initial } from "../Initial";
import { type Access, device, type Invite, type Offer, useAction, useLinks } from "../links";
import { AgentChoices, AgentTerms, Hint, Problem, TextButton, useOwnAgents } from "./parts";
import { shortName } from "./sharing";

type Side = "invite" | "join";
type Gives = Exclude<Access, "none">;

export function YourName() {
  const { links } = useLinks();
  const [name, setName] = useState(links?.person.name ?? "");
  const { problem, run } = useAction();
  const field = useId();
  const save = () => {
    if (name.trim() !== links?.person.name) void run(() => device.introduce(name.trim()));
  };
  return (
    <div className="flex items-center gap-3">
      <Initial name={name.trim() || "?"} className="size-12 shrink-0 rounded-[28%]" />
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

export function Add({
  link,
  gives = "guest",
  share,
  close,
}: {
  link: string | null;
  gives?: Gives;
  /** Opens the list of shared projects instead. */
  share: () => void;
  close: () => void;
}) {
  const [side, setSide] = useState<Side>(link === null ? "invite" : "join");
  const top = (
    <>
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
    </>
  );
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>Add people and devices</DialogTitle>
        <DialogDescription>
          Connect with one link. It works between any two networks and lasts until either of you
          disconnects.
        </DialogDescription>
      </DialogHeader>
      {side === "invite" ? (
        <InviteSide top={top} first={gives} share={share} />
      ) : (
        <JoinSide top={top} given={link ?? ""} close={close} />
      )}
    </DialogPopup>
  );
}

const WHO = [
  {
    gives: "guest",
    Icon: UsersIcon,
    title: "Someone else",
    detail:
      "They see the projects you share and follow every thread in them live. They run agents here only if you turn that on below.",
  },
  {
    gives: "owner",
    Icon: MonitorSmartphoneIcon,
    title: "My own device",
    detail:
      "Each device can do everything on the other, including commands and files. Only for computers that are yours.",
  },
] satisfies { gives: Gives; Icon: typeof UsersIcon; title: string; detail: string }[];

function InviteSide({ top, first, share }: { top: ReactNode; first: Gives; share: () => void }) {
  const { links } = useLinks();
  const [gives, setGives] = useState<Gives>(first);
  const [ai, setAi] = useState<string[]>([]);
  const [invite, setInvite] = useState<Invite | null>(null);
  const { busy, problem, run } = useAction();
  const own = useOwnAgents();
  const names = (own ?? []).filter(({ id }) => ai.includes(id)).map(({ name }) => name);
  const shared = links?.shared_projects.length ?? 0;

  if (invite?.link) {
    return (
      <DialogPanel>
        {top}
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
              : `They will see ${shared === 1 ? "the project" : `the ${shared} projects`} you share${names.length > 0 ? ` and can use your ${names.join(", ")} there` : ""}. `}
            <TextButton onClick={share}>Choose shared projects</TextButton>
          </p>
        ) : null}
      </DialogPanel>
    );
  }
  return (
    <>
      <DialogPanel>
        {top}
        <RadioGroup
          aria-label="Who is the link for?"
          value={gives}
          onValueChange={(next) => (next === "guest" || next === "owner") && setGives(next)}
          className="gap-2"
        >
          {WHO.map(({ gives: value, Icon, title, detail }) => (
            <label
              key={value}
              className={cn(
                "flex cursor-pointer gap-3 rounded-lg border border-border/65 p-3 hover:bg-accent",
                gives === value && "border-primary/60",
              )}
            >
              <Icon className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
              <span className="min-w-0 flex-1 space-y-0.5">
                <span className="block font-medium text-sm">{title}</span>
                <span className="block text-muted-foreground text-xs">{detail}</span>
              </span>
              <Radio value={value} aria-label={title} className="mt-0.5" />
            </label>
          ))}
        </RadioGroup>
        {gives === "guest" ? (
          <section className="space-y-2" aria-label="AI they can use">
            <h3 className="font-medium text-sm">AI they can use</h3>
            <AgentChoices value={ai} onChange={setAi} disabled={busy} />
            <AgentTerms any={ai.length > 0} />
          </section>
        ) : null}
        <p className="text-muted-foreground text-xs">
          A link takes this computer online. Devices find each other through the public iroh relays,
          which can't read what they send. For someone without the app, open a thread and choose
          “Share with guest” in its menu.
        </p>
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
      </DialogPanel>
      <DialogFooter>
        <div className="w-full space-y-2">
          <Problem>{problem}</Problem>
          <Button
            className="w-full"
            disabled={busy}
            onClick={() =>
              void run(async () =>
                setInvite(await device.invite(gives, gives === "guest" ? ai : [])),
              )
            }
          >
            {busy ? "Creating…" : "Create link"}
          </Button>
        </div>
      </DialogFooter>
    </>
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

function JoinSide({ top, given, close }: { top: ReactNode; given: string; close: () => void }) {
  const [link, setLink] = useState(given);
  const [offer, setOffer] = useState<Offer | null>(null);
  const [unreadable, setUnreadable] = useState(false);
  const [mutual, setMutual] = useState(false);
  const [ai, setAi] = useState<string[]>([]);
  const { busy, problem, run } = useAction();
  const mine = (useOwnAgents() ?? []).filter(
    ({ provider }) => provider.auth.status !== "unauthenticated",
  );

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
      className="contents"
      onSubmit={(event) => {
        event.preventDefault();
        const guest = mutual && offer?.access === "guest";
        void run(() => device.accept(link.trim(), guest ? "guest" : "none", guest ? ai : [])).then(
          (done) => done && close(),
        );
      }}
    >
      <DialogPanel>
        {top}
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
              <Initial name={offer.person} className="size-10 shrink-0 rounded-[28%]" />
              <p className="min-w-0 text-sm">
                <b className="font-medium">{offer.person}</b> invites you to{" "}
                <b className="font-medium">{offer.device}</b>.
              </p>
            </div>
            {offer.access === "owner" ? (
              <p className="rounded-lg bg-warning/10 p-3 text-sm">
                This link is for your own second device. Whoever made it gets full control of this
                computer: its files, commands and agents. Only connect if you made the link
                yourself.
              </p>
            ) : (
              <>
                {mine.length > 0 ? (
                  <p className="rounded-lg border border-border/65 p-3 text-muted-foreground text-xs">
                    <span className="block font-medium text-foreground text-sm">
                      Your own AI comes with you: {mine.map(({ name }) => name).join(", ")}
                    </span>
                    Threads you run with it stay on this computer and use your copy of the project.
                  </p>
                ) : null}
                <label className="flex cursor-pointer items-start gap-2 text-sm">
                  <Checkbox className="mt-0.5" checked={mutual} onCheckedChange={setMutual} />
                  <span>
                    Also let them use this device
                    <span className="block text-muted-foreground text-xs">
                      They see the projects you share and follow the threads in them.
                    </span>
                  </span>
                </label>
                {mutual ? (
                  <section
                    className="space-y-2"
                    aria-label={`AI ${shortName(offer.person)} can use here`}
                  >
                    <h3 className="font-medium text-sm">
                      AI {shortName(offer.person)} can use here
                    </h3>
                    <AgentChoices value={ai} onChange={setAi} disabled={busy} />
                    <AgentTerms any={ai.length > 0} />
                  </section>
                ) : null}
              </>
            )}
          </>
        ) : null}
      </DialogPanel>
      <DialogFooter>
        <div className="w-full space-y-2">
          <Problem>{problem}</Problem>
          <Button type="submit" className="w-full" disabled={busy || !offer}>
            {busy
              ? "Connecting…"
              : offer?.access === "owner"
                ? "This is my link, connect"
                : "Connect"}
          </Button>
        </div>
      </DialogFooter>
    </form>
  );
}
