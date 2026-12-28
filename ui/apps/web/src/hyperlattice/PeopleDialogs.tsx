import { Button } from "../components/ui/button";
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
import { type Access, device, type LinkedDevice, useAction } from "./links";
import type { Person } from "./people-state";
import { Add, YourName } from "./people/AddDialog";
import { AgentChoices, AgentTerms, Problem } from "./people/parts";
import { Share } from "./people/ShareDialog";
import { guestLinks, sharedWith, shortName } from "./people/sharing";

/** What the sidebar has open on top of it. */
export type Opened =
  | { kind: "add"; gives?: Exclude<Access, "none"> }
  | { kind: "join"; link: string }
  | { kind: "name" }
  /** What a person sees, by their key. */
  | { kind: "share"; person: string }
  /** The key of the person who may use the AI chosen here. */
  | { kind: "ai"; person: string }
  | { kind: "unlink"; name: string; links: LinkedDevice[] };

type Navigation = { people: Person[]; close: () => void };

export function PeopleDialog({
  opened: wanted,
  ...navigation
}: { opened: Opened | null } & Navigation) {
  // They may disconnect while their dialog is open.
  const gone =
    (wanted?.kind === "ai" || wanted?.kind === "share") &&
    !navigation.people.some(({ key }) => key === wanted.person);
  const opened = gone ? null : wanted;
  return (
    <Dialog open={opened !== null} onOpenChange={(open) => !open && navigation.close()}>
      {opened ? <Content opened={opened} {...navigation} /> : null}
    </Dialog>
  );
}

function Content({ opened, people, close }: { opened: Opened } & Navigation) {
  switch (opened.kind) {
    case "add":
      return <Add link={null} {...(opened.gives ? { gives: opened.gives } : {})} close={close} />;
    case "join":
      return <Add key={opened.link} link={opened.link} close={close} />;
    case "name":
      return <Name close={close} />;
    case "share":
    case "ai": {
      const person = people.find(({ key }) => key === opened.person);
      if (!person) return null;
      return opened.kind === "ai" ? (
        <Ai person={person} close={close} />
      ) : (
        <Share person={person} close={close} />
      );
    }
    case "unlink":
      return <Unlink name={opened.name} links={opened.links} close={close} />;
    default: {
      const _exhaustive: never = opened;
      return _exhaustive;
    }
  }
}

function Name({ close }: { close: () => void }) {
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>Edit your profile</DialogTitle>
        <DialogDescription>Everyone you connect with sees your name and picture.</DialogDescription>
      </DialogHeader>
      <DialogPanel>
        <YourName />
      </DialogPanel>
      <DialogFooter>
        <DialogAction onClick={close}>Done</DialogAction>
      </DialogFooter>
    </DialogPopup>
  );
}

/** Which of your agents someone may run on this computer. */
function Ai({ person, close }: { person: Person; close: () => void }) {
  const { busy, problem, run } = useAction();
  const devices = guestLinks(person);
  const ai = sharedWith(person);
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>What {shortName(person.name)} can use</DialogTitle>
        <DialogDescription>
          {devices.length === 0
            ? "Send them a link first."
            : "In the projects you share. It uses your plan."}
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        {devices.length > 0 ? (
          <>
            <AgentChoices
              value={ai}
              disabled={busy}
              onChange={(next) =>
                void run(() =>
                  device.shareAi(
                    devices.map(({ id }) => id),
                    next,
                  ),
                )
              }
            />
            <AgentTerms any={ai.length > 0} />
          </>
        ) : null}
        <Problem>{problem}</Problem>
      </DialogPanel>
      <DialogFooter>
        <DialogAction onClick={close}>Done</DialogAction>
      </DialogFooter>
    </DialogPopup>
  );
}

function Unlink({
  name,
  links,
  close,
}: {
  name: string;
  links: LinkedDevice[];
  close: () => void;
}) {
  const { busy, problem, run } = useAction();
  const disconnect = async () => {
    for (const { id } of links) await device.unlink(id);
  };
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>Disconnect {name}?</DialogTitle>
        <DialogDescription>
          {links.length > 1
            ? `This disconnects ${links.map((link) => link.name).join(" and ")}. `
            : ""}
          {links.some(({ gives }) => gives === "guest")
            ? "What they have running or waiting on this computer stops. "
            : ""}
          Threads stay where they are. You need a new link to connect again.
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
          onClick={() => void run(disconnect).then((done) => done && close())}
        >
          Disconnect
        </Button>
      </DialogFooter>
    </DialogPopup>
  );
}
