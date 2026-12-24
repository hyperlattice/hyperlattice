import { scopeProjectRef } from "@t3tools/client-runtime/environment";
import { useState } from "react";
import { TerminalIcon } from "lucide-react";
import { SidebarInset } from "../../components/ui/sidebar";
import { Button } from "../../components/ui/button";
import { WorkspacePageHeader } from "../../components/WorkspacePageHeader";
import { ownsTitleBar } from "../../env";
import { useProjects } from "../../state/entities";
import { usePrimaryEnvironmentId } from "../../state/environments";
import { useNewThreadHandler } from "../../hooks/useHandleNewThread";
import { useApps } from "../apps/apps";
import { Choose } from "../apps/AppsPage";
import { useAction } from "../links";
import { Problem } from "../people/parts";
import { commands, launch } from "./launch";
import { openCommandPalette } from "../../commandPaletteBus";
import { useScratchProject } from "../../hooks/useScratchProject";

export function Launcher() {
  const { apps, problem } = useApps();
  const primary = usePrimaryEnvironmentId();
  const projects = useProjects().filter((p) => p.environmentId === primary && p.archivedAt == null);
  const [selected, select] = useState("");
  const project = projects.find((p) => p.id === selected) ?? projects[0];
  const scratch = useScratchProject();
  const open = useNewThreadHandler();
  const action = useAction();
  const start = (name?: keyof typeof commands) =>
    void action.run(async () => {
      const target = project ?? (primary && (await scratch.openScratchProject(primary)));
      if (!target) return;
      const draft = await open(scopeProjectRef(target.environmentId, target.id), {
        exactProject: true,
      });
      if (!draft) throw new Error("Could not open this workspace.");
      if (name) launch({ environmentId: target.environmentId, threadId: draft.threadId, name });
    });

  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden">
      <WorkspacePageHeader electron={ownsTitleBar}>Hyperlattice</WorkspacePageHeader>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto max-w-lg space-y-8 px-6 py-[10vh]">
          <section className="space-y-4">
            <h1 className="text-2xl font-semibold tracking-tight">Where do you want to work?</h1>
            {primary ? (
              <>
                {project ? (
                  <select
                    aria-label="Local workspace"
                    className="w-full rounded-lg border border-border bg-background p-2 text-sm"
                    value={project.id}
                    onChange={(e) => select(e.target.value)}
                  >
                    {projects.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.workspaceRoot}
                      </option>
                    ))}
                  </select>
                ) : (
                  <Button
                    variant="outline"
                    onClick={() => openCommandPalette({ open: "add-project" })}
                  >
                    Add a project
                  </Button>
                )}
                <div className="grid grid-cols-2 gap-2">
                  {(Object.keys(commands) as (keyof typeof commands)[]).map((name) => (
                    <Button
                      variant="outline"
                      key={name}
                      disabled={action.busy}
                      onClick={() => start(name)}
                    >
                      <TerminalIcon />
                      {name}
                    </Button>
                  ))}
                </div>
                <p className="text-xs text-muted-foreground">
                  {!project && "Using your scratch folder. "}CLIs run in your local terminal with
                  your existing sign-in. Install the CLI first.
                </p>
                <Button className="w-full" disabled={action.busy} onClick={() => start()}>
                  New chat thread
                </Button>
              </>
            ) : (
              <p className="text-sm text-muted-foreground">
                Open a local project to launch a terminal or CLI.
              </p>
            )}
            <Problem>{action.problem ?? problem}</Problem>
          </section>
          {apps && (
            <section className="border-t border-border pt-6">
              <Choose apps={apps} />
            </section>
          )}
        </div>
      </div>
    </SidebarInset>
  );
}
