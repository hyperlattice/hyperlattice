import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentProject } from "@t3tools/client-runtime/state/shell";
import type { ScopedThreadRef } from "@t3tools/contracts";
import { useRouter } from "@tanstack/react-router";
import { ForwardIcon, LightbulbIcon } from "lucide-react";
import { type ReactNode, useState } from "react";

import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogDescription,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../../components/ui/dialog";
import { Input } from "../../components/ui/input";
import { useComposerDraftStore } from "../../composerDraftStore";
import { useNewThreadHandler } from "../../hooks/useHandleNewThread";
import { useQuietThreadShell } from "../../state/entities";
import { usePrimaryEnvironmentId } from "../../state/environments";
import { buildThreadRouteParams } from "../../threadRoutes";
import { readOwner } from "../ai/owners";
import { useAction, useLinks } from "../links";
import { Hint, Problem } from "../people/parts";
import type { Message } from "../talk/talks";
import { maySee, ownCopyOf, ownProjects } from "./access";
import { appended, continuePrompt, readMessage, visibleText } from "./message";

/** Someone by the identity of their link, with the name that they chose. */
type Sender = { id: string; name: string };
type Markdown = (text: string) => ReactNode;

/** The text of a message. Handoffs and suggestions also get what you can do with them. */
export function ReceivedText({
  message,
  from,
  markdown,
}: {
  message: Message;
  from: Sender;
  markdown: Markdown;
}) {
  const read = readMessage(message.text);
  if (read === null) return markdown(message.text);
  if (read.kind === "suggestion") {
    return message.mine ? (
      <Card icon={<LightbulbIcon />} title="Suggestion for" name={read.title}>
        {markdown(read.body)}
      </Card>
    ) : (
      <Suggestion
        thread={read.thread}
        body={read.body}
        from={from}
        markdown={markdown}
        otherwise={markdown(message.text)}
      />
    );
  }
  return (
    <Card icon={<ForwardIcon />} title="Handoff">
      {markdown(read.body)}
      {message.mine ? null : (
        <div className="flex flex-wrap items-center gap-2 pt-2">
          <Continue repository={read.repository} body={read.body} from={from} />
          {read.thread ? <OpenThread thread={read.thread} from={from} /> : null}
        </div>
      )}
    </Card>
  );
}

const Card = ({
  icon,
  title,
  name,
  children,
}: {
  icon: ReactNode;
  title: string;
  name?: string;
  children: ReactNode;
}) => (
  <section className="my-1 max-w-2xl rounded-lg border border-border bg-card px-3 py-2">
    <h3 className="flex items-center gap-1.5 pb-1 font-medium text-muted-foreground text-xs [&>svg]:size-3.5 [&>svg]:shrink-0">
      {icon}
      <span className="shrink-0">{title}</span>{" "}
      {name === undefined ? null : <bdi className="truncate text-foreground">{name}</bdi>}
    </h3>
    {children}
  </section>
);

function Suggestion({
  thread: ref,
  body,
  from,
  markdown,
  otherwise,
}: {
  thread: ScopedThreadRef;
  body: string;
  from: Sender;
  markdown: Markdown;
  otherwise: ReactNode;
}) {
  const { links } = useLinks();
  const router = useRouter();
  const here = usePrimaryEnvironmentId() === ref.environmentId;
  const thread = useQuietThreadShell(here ? ref : null);
  // Anyone can name any thread, so only those that the sender may see count.
  if (!thread || thread.archivedAt || thread.deletedAt || !maySee(links, from.id, thread)) {
    return otherwise;
  }
  const put = () => {
    const drafts = useComposerDraftStore.getState();
    const before = drafts.getComposerDraft(ref)?.prompt ?? "";
    drafts.setPrompt(ref, appended(before, visibleText(body)));
    void router.navigate({ to: "/$environmentId/$threadId", params: buildThreadRouteParams(ref) });
  };
  return (
    <Card icon={<LightbulbIcon />} title="Suggestion for" name={thread.title}>
      {markdown(body)}
      <div className="pt-2">
        <Button size="sm" variant="outline" onClick={put}>
          Put in the composer
        </Button>
      </div>
    </Card>
  );
}

function OpenThread({ thread: ref, from }: { thread: ScopedThreadRef; from: Sender }) {
  // `readOwner` depends on them.
  useLinks();
  const router = useRouter();
  const thread = useQuietThreadShell(ref);
  const owner = readOwner(ref.environmentId);
  if (!thread || owner.kind !== "other" || owner.id !== from.id) return null;
  return (
    <Button
      size="sm"
      variant="ghost"
      onClick={() =>
        void router.navigate({
          to: "/$environmentId/$threadId",
          params: buildThreadRouteParams(ref),
        })
      }
    >
      Open the thread
    </Button>
  );
}

function Continue({
  repository,
  body,
  from,
}: {
  repository: string | null;
  body: string;
  from: Sender;
}) {
  const newThread = useNewThreadHandler();
  const { busy, problem, run } = useAction();
  const [picking, setPicking] = useState(false);
  const start = async (project: EnvironmentProject) => {
    const place = scopeProjectRef(project.environmentId, project.id);
    // Only a draft: an agent reads it once you press send.
    const prompt = continuePrompt(from.name, body);
    if (await run(() => newThread(place, { prompt, exactProject: true }))) setPicking(false);
  };
  return (
    <>
      <Button
        size="sm"
        variant="outline"
        disabled={busy}
        onClick={() => {
          const own = ownCopyOf(repository);
          if (own) void start(own);
          else setPicking(true);
        }}
      >
        Continue in my project
      </Button>
      {picking ? null : <Problem>{problem}</Problem>}
      <Dialog open={picking} onOpenChange={setPicking}>
        {picking ? (
          <PickProject problem={problem} busy={busy} onPick={(project) => void start(project)} />
        ) : null}
      </Dialog>
    </>
  );
}

const MOST = 50;

function PickProject({
  busy,
  problem,
  onPick,
}: {
  busy: boolean;
  problem: string | null;
  onPick: (project: EnvironmentProject) => void;
}) {
  const [projects] = useState(ownProjects);
  const [search, setSearch] = useState("");
  const looked = search.trim().toLowerCase();
  const found = projects.filter(({ title, workspaceRoot }) =>
    `${title} ${workspaceRoot}`.toLowerCase().includes(looked),
  );
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>Continue in which project?</DialogTitle>
        <DialogDescription>
          No project of yours is known to be the same repository. Nothing starts until you press
          send.
        </DialogDescription>
      </DialogHeader>
      <DialogPanel className="space-y-2">
        {projects.length > 8 ? (
          <Input
            type="search"
            aria-label="Search projects"
            placeholder="Search projects"
            value={search}
            onChange={(event) => setSearch(event.currentTarget.value)}
          />
        ) : null}
        {found.length === 0 ? (
          <Hint>{looked ? "No project matches." : "Add a project first."}</Hint>
        ) : (
          <ul>
            {found.slice(0, MOST).map((project) => (
              <li key={`${project.environmentId}/${project.id}`}>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => onPick(project)}
                  className="block w-full cursor-pointer rounded-md px-2 py-1.5 text-start outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                >
                  <bdi className="block truncate font-medium text-sm">{project.title}</bdi>
                  <bdi className="block truncate text-muted-foreground text-xs">
                    {project.workspaceRoot}
                  </bdi>
                </button>
              </li>
            ))}
          </ul>
        )}
        {found.length > MOST ? <Hint>Search to find the others.</Hint> : null}
        <Problem>{problem}</Problem>
      </DialogPanel>
    </DialogPopup>
  );
}
