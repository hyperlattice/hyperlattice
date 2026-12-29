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
import {
  type Access,
  describe,
  device,
  type Invite,
  type Offer,
  useAction,
  useLinks,
} from "../links";
import { Avatar } from "./Avatar";
import { PicturePicker } from "./PicturePicker";
import {
  AgentChoices,
  AgentTerms,
  Hint,
  Problem,
  ProjectChoices,
  SecretsWarning,
  useOwnAgents,
  useOwnProjects,
} from "./parts";
import { sayInvite, shortName } from "./sharing";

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
      <Avatar person="you" name={name.trim() || "?"} className="size-16 shrink-0 rounded-[28%]" />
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
          onKeyDown={(event) => {
            if (event.key !== "Enter") return;
            // The field may be in the form that accepts an invitation. This is not a yes to that.
            event.preventDefault();
            save();
          }}
        />
        <Problem>{problem}</Problem>
        <PicturePicker />
      </div>
    </div>
  );
}

export function Add({
  link,
  gives = "guest",
  close,
}: {
  link: string | null;
  gives?: Gives;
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
          One link connects you, on any network. You choose what they see and use.
        </DialogDescription>
      </DialogHeader>
      {side === "invite" ? (
        <InviteSide top={top} first={gives} />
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
    detail: "Sees only what you share.",
  },
  {
    gives: "owner",
    Icon: MonitorSmartphoneIcon,
    title: "My own device",
    detail: "Full control both ways. Only for your own computers.",
  },
] satisfies { gives: Gives; Icon: typeof UsersIcon; title: string; detail: string }[];

const sayTime = (time: string) =>
  new Date(time).toLocaleString([], { weekday: "short", hour: "numeric", minute: "2-digit" });

function InviteSide({ top, first }: { top: ReactNode; first: Gives }) {
  const { links, problem: unreachable } = useLinks();
  const [gives, setGives] = useState<Gives>(first);
  const [ai, setAi] = useState<string[]>([]);
  const [projects, setProjects] = useState<string[]>([]);
  const [past, setPast] = useState(false);
  const [created, setCreated] = useState<{ invite: Invite; summary: string[] } | null>(null);
  const { busy, problem, run } = useAction();
  const seen = useOwnProjects().filter(({ id }) => projects.includes(id));
  const lent = (useOwnAgents() ?? []).filter(({ id, refusal }) => !refusal && ai.includes(id));
  const summary = sayInvite(
    seen.map(({ title }) => title),
    past,
    lent.map(({ name }) => name),
  );

  if (created?.invite.link) {
    const { invite } = created;
    const open =
      busy || unreachable !== null || links?.invites.some(({ id }) => id === invite.id) === true;
    return (
      <DialogPanel>
        {top}
        {open ? (
          <>
            <Hint>
              {invite.access === "owner"
                ? "Open it on your other device. It gives full control, so send it to nobody."
                : "Send this link privately. In Hyperlattice they can open Add people, choose “I have a link” and paste it."}
            </Hint>
            <CopyLink link={created.invite.link} />
          </>
        ) : (
          <p role="status" className="text-sm">
            This link was used or has expired. Look under People to see who connected.
          </p>
        )}
        {invite.access === "guest" ? (
          <ul className="space-y-1 rounded-lg border border-border/65 p-3 text-sm">
            {created.summary.map((line) => (
              <li key={line} className="wrap-anywhere">
                {line}
              </li>
            ))}
            <li className="text-muted-foreground text-xs">
              You can change this any time: click their name under People.
            </li>
          </ul>
        ) : null}
        {open ? (
          <>
            <Hint>Works once, until {sayTime(invite.expires_at)}. Keep this computer on.</Hint>
            <Problem>{problem}</Problem>
            <Button
              variant="outline"
              disabled={busy}
              onClick={() =>
                void run(async () => {
                  await device.withdraw(invite.id);
                  setCreated(null);
                })
              }
            >
              {busy ? "Withdrawing…" : "Withdraw link"}
            </Button>
          </>
        ) : (
          // Withdrawing it now would not disconnect whoever used it.
          <Button variant="outline" onClick={() => setCreated(null)}>
            Create another link
          </Button>
        )}
      </DialogPanel>
    );
  }
  return (
    <>
      <DialogPanel>
        {top}
        <RadioGroup
          aria-label="Who is the link for?"
          disabled={busy}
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
          <>
            <section className="space-y-2" aria-label="Projects they see">
              <h3 className="font-medium text-sm">Projects they see</h3>
              <ProjectChoices
                value={projects}
                onChange={(next) => {
                  setProjects(next);
                  if (next.length === 0) setPast(false);
                }}
                disabled={busy}
              />
              {projects.length > 0 ? (
                <>
                  <label className="flex cursor-pointer items-center gap-2 text-sm">
                    <Checkbox checked={past} disabled={busy} onCheckedChange={setPast} />
                    Also show threads from before they join
                  </label>
                  <SecretsWarning />
                </>
              ) : null}
            </section>
            <section className="space-y-2" aria-label="AI they can use">
              <h3 className="font-medium text-sm">AI they can use</h3>
              <AgentChoices value={ai} onChange={setAi} disabled={busy} />
              <AgentTerms any={ai.length > 0} />
            </section>
          </>
        ) : null}
        {links && links.invites.length > 0 ? (
          <ul className="divide-y divide-border/65 border-border/65 border-t">
            {links.invites.map((open) => (
              <li key={open.id} className="flex items-center gap-2 py-2 text-sm">
                <span className="min-w-0 flex-1">
                  <span className="block">
                    Open link for {open.access === "owner" ? "your own device" : "someone else"}
                  </span>
                  <span className="block text-muted-foreground text-xs">
                    Works until {sayTime(open.expires_at)}
                  </span>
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
          <p
            role="status"
            className="max-h-20 overflow-y-auto wrap-anywhere text-muted-foreground text-xs"
          >
            {gives === "owner"
              ? "Both devices will have full control of each other."
              : seen.length === 0 && lent.length === 0
                ? "Connect for messages only. Pick a project above to share new threads."
                : summary.join(" ")}
          </p>
          <Problem>{problem}</Problem>
          <Button
            className="w-full"
            disabled={busy}
            onClick={() =>
              void run(async () => {
                const invite =
                  gives === "guest"
                    ? await device.invite(
                        gives,
                        lent.map(({ id }) => id),
                        seen.map(({ id }) => id),
                        seen.length > 0 && past,
                      )
                    : await device.invite(gives);
                setCreated({ invite, summary });
              })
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
  const [failed, setFailed] = useState(false);
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    onCopy: () => setFailed(false),
    onError: () => setFailed(true),
  });
  return (
    <div className="space-y-2">
      <button
        type="button"
        // The button that made the link is gone.
        autoFocus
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
      <span role="status" className="sr-only">
        {isCopied ? "Copied" : null}
      </span>
      {failed ? (
        <>
          <Problem>Couldn’t copy the link. Select it here and copy it yourself.</Problem>
          <p className="select-all wrap-anywhere font-mono text-xs">{link}</p>
        </>
      ) : null}
    </div>
  );
}

function JoinSide({ top, given, close }: { top: ReactNode; given: string; close: () => void }) {
  const [link, setLink] = useState(given);
  const [offer, setOffer] = useState<Offer | null>(null);
  const [unreadable, setUnreadable] = useState<string | null>(null);
  const [mutual, setMutual] = useState(false);
  const [ai, setAi] = useState<string[]>([]);
  const [joined, setJoined] = useState<Offer | null>(null);
  const { busy, problem, run } = useAction();
  const mine = (useOwnAgents() ?? []).filter(
    ({ provider }) => provider.auth.status !== "unauthenticated",
  );

  useEffect(() => {
    let current = true;
    setOffer(null);
    setUnreadable(null);
    if (link.trim() === "") return;
    device.read(link.trim()).then(
      (read) => current && setOffer(read),
      // Not always the link's fault: the daemon may not answer.
      (error: unknown) => current && setUnreadable(describe(error)),
    );
    return () => {
      current = false;
    };
  }, [link]);

  if (joined) {
    const name = shortName(joined.person);
    return (
      <>
        <DialogPanel>
          <p role="status" className="wrap-anywhere font-medium text-sm">
            You're connected with {joined.person}
          </p>
          <Hint>
            {joined.access === "owner"
              ? "This device is now one of yours. Click your own tile under People to start a thread on another one."
              : `Click ${name} under People to see the threads they share with you.`}
          </Hint>
          {joined.access === "guest" && mutual ? (
            <Hint>They see none of your projects yet. Click {name}, then “Share projects”.</Hint>
          ) : null}
        </DialogPanel>
        <DialogFooter>
          <Button className="w-full" onClick={close}>
            Done
          </Button>
        </DialogFooter>
      </>
    );
  }
  return (
    <form
      className="contents"
      onSubmit={(event) => {
        event.preventDefault();
        if (!offer || busy) return;
        const guest = mutual && offer?.access === "guest";
        void run(() => device.accept(link.trim(), guest ? "guest" : "none", guest ? ai : [])).then(
          (done) => done && setJoined(offer),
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
          disabled={busy}
          onChange={(event) => {
            setLink(event.currentTarget.value);
            setOffer(null);
            setMutual(false);
            setAi([]);
          }}
        />
        <Problem>{unreadable}</Problem>
        {offer ? (
          <>
            <div className="flex items-center gap-3">
              <Initial name={offer.person} className="size-10 shrink-0 rounded-[28%]" />
              <p className="min-w-0 wrap-anywhere text-sm">
                <b className="font-medium">{offer.person}</b> invites you to{" "}
                <b className="font-medium">{offer.device}</b>.
              </p>
            </div>
            {offer.access === "owner" ? (
              <p className="rounded-lg bg-warning/10 p-3 text-sm">
                This gives whoever made the link full control of this computer. Only connect if that
                was you.
              </p>
            ) : (
              <>
                {mine.length > 0 ? (
                  <p className="rounded-lg border border-border/65 p-3 text-muted-foreground text-xs">
                    <span className="block font-medium text-foreground text-sm">
                      Your own AI comes with you: {mine.map(({ name }) => name).join(", ")}
                    </span>
                    What you run with it stays on this computer.
                  </p>
                ) : null}
                <label className="flex cursor-pointer items-start gap-2 text-sm">
                  <Checkbox
                    className="mt-0.5"
                    checked={mutual}
                    disabled={busy}
                    onCheckedChange={setMutual}
                  />
                  <span>
                    Also let them use this device
                    <span className="block text-muted-foreground text-xs">
                      Nothing is shared until you choose it.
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
