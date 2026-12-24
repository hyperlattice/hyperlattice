import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import { isPickableProjectMember } from "@t3tools/client-runtime/state/project-grouping";
import { isScratchProject } from "@t3tools/client-runtime/state/projects";
import type { EnvironmentProject } from "@t3tools/client-runtime/state/shell";
import { shouldShowInstanceBadge } from "@t3tools/client-runtime/state/provider-instance-display";
import {
  AuthTerminalOperateScope,
  DEFAULT_SERVER_SETTINGS,
  type ModelSelection,
  type ScopedProjectRef,
} from "@t3tools/contracts";
import { resolveProjectSettings } from "@t3tools/shared/projectSettings";
import { useRouter } from "@tanstack/react-router";
import { PlusIcon, SquareTerminalIcon } from "lucide-react";
import { type KeyboardEvent, type ReactNode, useEffect, useState } from "react";

import { openCommandPalette } from "../../commandPaletteBus";
import { ProviderInstanceIcon } from "../../components/chat/ProviderInstanceIcon";
import { providerAuthLabel } from "../../components/settings/providerStatus";
import { Button } from "../../components/ui/button";
import { SidebarInset } from "../../components/ui/sidebar";
import { WorkspacePageHeader } from "../../components/WorkspacePageHeader";
import { useComposerDraftStore } from "../../composerDraftStore";
import { ownsTitleBar } from "../../env";
import { pickHomeProject } from "../../homeDraft";
import { useNewThreadHandler } from "../../hooks/useHandleNewThread";
import { useScratchProject } from "../../hooks/useScratchProject";
import { workspaceAreaProps } from "../../lib/workspaceFocus";
import type { ProviderInstanceEntry } from "../../providerInstances";
import {
  useAllEnvironmentShellsBootstrapped,
  useProjects,
  useQuietThreadShells,
} from "../../state/entities";
import {
  useEnvironmentProvidersIgnoringCheckedAt,
  useEnvironments,
  usePrimaryEnvironmentId,
} from "../../state/environments";
import { useEnvironmentScopeDenied } from "../../state/session";
import { ownerIn } from "../ai/owners";
import { usageOf } from "../ai/sources";
import { useApps } from "../apps/apps";
import { Choose } from "../apps/AppsPage";
import { useAction, useLinks } from "../links";
import { Hint, Problem, TextButton } from "../people/parts";
import { commandOf, selectionOf, startAgents } from "./agents";
import { type Command, launch } from "./launch";
import { focusFirstAgent, searchFor, type StartSearch } from "./newThread";

const keyOf = (project: EnvironmentProject) => `${project.environmentId} ${project.id}`;

/** Where every new thread starts: a project, and whose agent works in it. */
export function Launcher({ search = {} }: { search?: StartSearch }) {
  const router = useRouter();
  const { links } = useLinks();
  const { apps, problem: unreachable } = useApps();
  const { environments } = useEnvironments();
  const providers = useEnvironmentProvidersIgnoringCheckedAt();
  const primary = usePrimaryEnvironmentId();
  const threads = useQuietThreadShells();
  const loaded = useAllEnvironmentShellsBootstrapped();
  const everyProject = useProjects().filter(isPickableProjectMember);
  const { scratchEnvironmentId, scratchWorkspaceRootFor, openScratchProject } = useScratchProject();
  const lastAgent = useComposerDraftStore((store) => store.stickyActiveProvider);
  const open = useNewThreadHandler();
  const action = useAction();

  const placeOf = (id: string | null) =>
    environments.find(({ environmentId }) => environmentId === id) ?? null;
  const isYours = (id: string) => {
    const place = placeOf(id);
    return place !== null && ownerIn(links, place).kind === "you";
  };
  const asked = everyProject.find(
    (entry) => entry.environmentId === search.environment && entry.id === search.project,
  );
  // Someone else's project is only here if you came from it.
  const projects = everyProject.filter((entry) => entry === asked || isYours(entry.environmentId));
  const latest = pickHomeProject({
    projects: projects.filter((entry) => isYours(entry.environmentId)),
    threads,
    connectedEnvironmentIds: environments
      .filter(({ connection }) => connection.phase === "connected")
      .map(({ environmentId }) => environmentId),
    primary: placeOf(primary),
  });
  // Other threads go on meanwhile. They must not change the project under your hands.
  const [first, setFirst] = useState<string | null>(null);
  if (first === null && loaded && latest) setFirst(keyOf(latest));
  const project = asked ?? projects.find((entry) => keyOf(entry) === first) ?? latest;

  const scratch = scratchEnvironmentId(primary);
  const place = placeOf(project?.environmentId ?? scratch ?? primary);
  const environmentId = place?.environmentId ?? null;
  const settings = place?.serverConfig?.settings ?? DEFAULT_SERVER_SETTINGS;
  const found = environmentId === null ? undefined : providers.get(environmentId);
  // Until it is known where a thread goes, nothing may start one.
  const agents = startAgents(project || loaded ? found : undefined, settings, project?.id);
  const owner = place ? ownerIn(links, place) : null;
  const yours = owner?.kind === "you";
  const terminalDenied = useEnvironmentScopeDenied(environmentId, AuthTerminalOperateScope);
  const terminal = yours && !terminalDenied;
  const platform = place?.serverConfig?.environment.platform.os ?? "unknown";

  const preferred =
    resolveProjectSettings(settings, project?.id ?? null, project).settings.defaultModelSelection ??
    null;
  const usual =
    agents.ready.find(({ instanceId }) => instanceId === preferred?.instanceId) ??
    agents.ready.find(({ instanceId }) => instanceId === lastAgent) ??
    agents.ready[0];

  const listed = agents.ready.length > 0;
  useEffect(() => {
    // Agents can take a while to be found. Whoever types elsewhere by then goes on typing.
    if (listed && !document.activeElement?.matches("input, textarea, [contenteditable=true]")) {
      focusFirstAgent();
    }
  }, [listed]);

  const start = (agent?: ProviderInstanceEntry, command?: Command) => {
    if (action.busy) return;
    void action.run(async () => {
      let target: ScopedProjectRef | null = null;
      if (project) target = scopeProjectRef(project.environmentId, project.id);
      else if (scratch !== null) {
        const made = await openScratchProject(scratch);
        if (!made) return;
        target = scopeProjectRef(made.environmentId, made.id);
      }
      if (!target) throw new Error("Add a project first.");
      let selection: ModelSelection | null = null;
      if (agent) {
        const drafts = useComposerDraftStore.getState();
        const used = drafts.stickyModelSelectionByProvider[agent.instanceId];
        selection = selectionOf(agent, found ?? [], [preferred, used]);
        if (!selection) throw new Error(`${agent.displayName} has no model to work with yet.`);
        drafts.setStickyModelSelection(selection);
      }
      const draft = await open(target, {
        exactProject: true,
        ...(selection ? { agent: selection } : {}),
      });
      if (!draft) throw new Error("Could not open this project.");
      if (command) {
        launch({ environmentId: target.environmentId, threadId: draft.threadId, ...command });
      }
    });
  };
  const setUp = (agent?: ProviderInstanceEntry) =>
    void router.navigate({
      to: "/settings/providers",
      search: {
        ...(environmentId === null ? {} : { environmentId }),
        ...(agent ? { instanceId: agent.instanceId } : {}),
      },
    });

  const places = [...new Set(projects.map((entry) => entry.environmentId))];
  const options = (environment: string) =>
    projects
      .filter((entry) => entry.environmentId === environment)
      .map((entry) => (
        <option key={keyOf(entry)} value={keyOf(entry)}>
          {isScratchProject(entry, scratchWorkspaceRootFor(entry.environmentId))
            ? "No project"
            : `${entry.title} (${entry.workspaceRoot})`}
        </option>
      ));
  const every = [...agents.ready, ...agents.signedOut];
  // The apps are on this computer, whatever else the project is on.
  const folder =
    project &&
    project.environmentId === primary &&
    !isScratchProject(project, scratchWorkspaceRootFor(project.environmentId))
      ? project.workspaceRoot
      : "";

  return (
    <SidebarInset {...workspaceAreaProps("home", 1)} className="h-dvh min-h-0 overflow-hidden">
      <WorkspacePageHeader electron={ownsTitleBar}>Hyperlattice</WorkspacePageHeader>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto max-w-lg space-y-8 px-6 py-[8vh]">
          <section className="space-y-5">
            <h1 className="font-semibold text-2xl tracking-tight">New thread</h1>
            <div className="flex items-center gap-2">
              {project ? (
                <select
                  aria-label="Project"
                  className="h-9 min-w-0 flex-1 truncate rounded-lg border border-border bg-background px-2 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  value={keyOf(project)}
                  onChange={(event) => {
                    const next = projects.find((entry) => keyOf(entry) === event.target.value);
                    if (!next) return;
                    void router.navigate({
                      to: "/",
                      search: searchFor(scopeProjectRef(next.environmentId, next.id)),
                      replace: true,
                    });
                  }}
                >
                  {places.length > 1
                    ? places.map((id) => (
                        <optgroup key={id} label={placeOf(id)?.label ?? "Another device"}>
                          {options(id)}
                        </optgroup>
                      ))
                    : places.map(options)}
                </select>
              ) : (
                <div className="flex-1">
                  <Hint>
                    {!loaded
                      ? "Loading your projects…"
                      : scratch === null
                        ? "Add a project to start in."
                        : "No project yet. A thread starts in your scratch folder."}
                  </Hint>
                </div>
              )}
              <Button variant="outline" onClick={() => openCommandPalette({ open: "add-project" })}>
                <PlusIcon />
                Add a project
              </Button>
            </div>

            <section aria-label="Start with" onKeyDown={moveBetweenAgents}>
              <h2 className="px-2 pb-1 font-medium text-muted-foreground text-xs">Start with</h2>
              {owner?.kind === "other" ? (
                <div className="px-2 pb-1">
                  <Hint>
                    On {place?.label}, with {usageOf(owner.name)}.
                  </Hint>
                </div>
              ) : null}
              <ul>
                {agents.ready.map((agent) => {
                  const command = terminal ? commandOf(agent, settings, platform) : null;
                  return (
                    <Agent
                      key={agent.instanceId}
                      agent={agent}
                      every={every}
                      usual={agent === usual}
                      onClick={() => start(agent)}
                    >
                      {command === null ? null : (
                        <Button
                          size="sm"
                          variant="ghost"
                          className="text-muted-foreground"
                          aria-label={`${agent.displayName} in terminal`}
                          onClick={() => start(agent, { name: agent.displayName, command })}
                        >
                          In terminal
                        </Button>
                      )}
                    </Agent>
                  );
                })}
                {yours
                  ? agents.signedOut.map((agent) => (
                      <Agent
                        key={agent.instanceId}
                        agent={agent}
                        every={every}
                        label={`Sign in to ${agent.displayName}`}
                        onClick={() => setUp(agent)}
                      />
                    ))
                  : null}
                {terminal ? (
                  <Row
                    icon={<SquareTerminalIcon className="size-5 text-muted-foreground" />}
                    name="Terminal"
                    onClick={() => start(undefined, { name: "Terminal", command: "" })}
                  />
                ) : null}
              </ul>
              <div className="space-y-2 px-2 pt-2">
                {agents.checking ? (
                  <Hint>
                    {place && place.connection.phase !== "connected"
                      ? `Connecting to ${place.label}…`
                      : "Looking for your agents…"}
                  </Hint>
                ) : listed ? null : (
                  <Hint>
                    {yours
                      ? `No agent on ${place?.label ?? "this computer"} is ready to use.`
                      : "There is no agent that you can use here."}
                  </Hint>
                )}
                {yours ? (
                  <p className="text-muted-foreground text-xs">
                    Is one missing? <TextButton onClick={() => setUp()}>Set up agents</TextButton>
                  </p>
                ) : null}
                <Problem>{action.problem ?? unreachable}</Problem>
              </div>
            </section>
          </section>
          {apps ? (
            <section className="border-border border-t pt-6">
              <Choose apps={apps} start={folder} />
            </section>
          ) : null}
        </div>
      </div>
    </SidebarInset>
  );
}

/** The arrow keys go from one agent to the next. */
function moveBetweenAgents(event: KeyboardEvent<HTMLElement>) {
  const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
  if (step === 0) return;
  const rows = [...event.currentTarget.querySelectorAll<HTMLElement>("[data-start]")];
  const at = rows.findIndex((row) => row.closest("li")?.contains(document.activeElement));
  if (at < 0) return;
  event.preventDefault();
  rows[at + step]?.focus();
}

function Agent({
  agent,
  every,
  usual = false,
  label,
  onClick,
  children,
}: {
  agent: ProviderInstanceEntry;
  every: readonly ProviderInstanceEntry[];
  usual?: boolean;
  label?: string;
  onClick: () => void;
  children?: ReactNode;
}) {
  const { auth } = agent.snapshot;
  const account = [providerAuthLabel(auth), auth.email].filter(Boolean).join(" · ");
  return (
    <Row
      icon={
        <ProviderInstanceIcon
          driverKind={agent.driverKind}
          displayName={agent.displayName}
          accentColor={agent.accentColor}
          acpRegistryAgentId={agent.acpRegistryAgentId}
          acpRegistryIconUrl={agent.acpRegistryIconUrl}
          showBadge={shouldShowInstanceBadge(agent, every)}
        />
      }
      name={agent.displayName}
      detail={label ? "Not signed in" : account}
      label={label}
      usual={usual}
      onClick={onClick}
    >
      {label ? <span className="pe-2 text-muted-foreground text-xs">Sign in</span> : children}
    </Row>
  );
}

const Row = ({
  icon,
  name,
  detail,
  label,
  usual = false,
  onClick,
  children,
}: {
  icon: ReactNode;
  name: string;
  detail?: string | undefined;
  label?: string | undefined;
  usual?: boolean;
  onClick: () => void;
  children?: ReactNode;
}) => (
  <li className="flex items-center gap-1 rounded-lg focus-within:bg-accent hover:bg-accent">
    <button
      type="button"
      data-start
      data-workspace-focus-default={usual ? "" : undefined}
      aria-label={label ?? name}
      onClick={onClick}
      className="flex min-h-11 min-w-0 flex-1 cursor-pointer items-center gap-3 rounded-lg px-2 py-1.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      <span className="flex size-6 shrink-0 items-center justify-center">{icon}</span>
      <span className="min-w-0 flex-1">
        <span className="block truncate font-medium text-sm">{name}</span>
        {detail ? (
          <span className="block truncate text-muted-foreground text-xs">{detail}</span>
        ) : null}
      </span>
    </button>
    {children}
  </li>
);
