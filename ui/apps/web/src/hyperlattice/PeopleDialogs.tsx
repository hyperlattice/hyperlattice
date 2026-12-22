import { useState } from "react";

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
import { Input } from "../components/ui/input";
import { Switch } from "../components/ui/switch";
import { useProjects } from "../state/entities";
import { usePrimaryEnvironmentId } from "../state/environments";
import { type Access, device, type LinkedDevice, useAction, useLinks } from "./links";
import type { Person } from "./people-state";
import { Add, YourName } from "./people/AddDialog";
import { AgentChoices, AgentTerms, Hint, Problem, TextButton } from "./people/parts";
import { guestLinks, sharedWith, shortName } from "./people/sharing";

/** What the sidebar has open on top of it. */
export type Opened =
  | { kind: "add"; gives?: Exclude<Access, "none"> }
  | { kind: "join"; link: string }
  | { kind: "name" }
  | { kind: "share" }
  /** The key of the person who may use the AI chosen here. */
  | { kind: "ai"; person: string }
  | { kind: "unlink"; name: string; links: LinkedDevice[] };

type Navigation = { people: Person[]; open: (opened: Opened) => void; close: () => void };

export function PeopleDialog({
  opened: wanted,
  ...navigation
}: { opened: Opened | null } & Navigation) {
  // They may disconnect while their dialog is open.
  const gone = wanted?.kind === "ai" && !navigation.people.some(({ key }) => key === wanted.person);
  const opened = gone ? null : wanted;
  return (
    <Dialog open={opened !== null} onOpenChange={(open) => !open && navigation.close()}>
      {opened ? <Content opened={opened} {...navigation} /> : null}
    </Dialog>
  );
}

function Content({ opened, people, open, close }: { opened: Opened } & Navigation) {
  const share = () => open({ kind: "share" });
  switch (opened.kind) {
    case "add":
      return (
        <Add
          link={null}
          {...(opened.gives ? { gives: opened.gives } : {})}
          share={share}
          close={close}
        />
      );
    case "join":
      return <Add key={opened.link} link={opened.link} share={share} close={close} />;
    case "name":
      return <Name close={close} />;
    case "share":
      return <Share close={close} />;
    case "ai": {
      const person = people.find(({ key }) => key === opened.person);
      return person && <Ai person={person} share={share} close={close} />;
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
        <DialogTitle>Edit your name</DialogTitle>
        <DialogDescription>Everyone you are connected with sees it.</DialogDescription>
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
function Ai({ person, share, close }: { person: Person; share: () => void; close: () => void }) {
  const { links } = useLinks();
  const { busy, problem, run } = useAction();
  const devices = guestLinks(person);
  const ai = sharedWith(person);
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>What {shortName(person.name)} can use</DialogTitle>
        <DialogDescription>
          {devices.length === 0
            ? `${person.name} can't open this computer. Create a link for them first.`
            : "Your agents on this computer, for threads in the projects you share."}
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
            {links?.shared_projects.length === 0 ? (
              <Hint>
                You share no projects yet, so there is nothing to use it on.{" "}
                <TextButton onClick={share}>Choose shared projects</TextButton>
              </Hint>
            ) : null}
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
          Everyone you connected with as someone else sees these projects with all their threads.
          They can run agents in them only with the AI you let them use. Your own devices see
          everything anyway.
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
                        on ? [...shared, project.id] : shared.filter((id) => id !== project.id),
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
          Neither side can use the other's devices any more. Threads stay where they are. You need a
          new link to connect again.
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
