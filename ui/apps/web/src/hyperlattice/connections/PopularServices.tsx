import { type EnvironmentId, type McpServerConfig, suggestMcpServerName } from "@t3tools/contracts";
import { Link } from "@tanstack/react-router";
import { useMessages } from "gt-react";
import { CheckIcon, PlusIcon } from "lucide-react";

import { SettingsSection } from "../../components/settings/settingsLayout";
import { Button, InlineButton } from "../../components/ui/button";
import { toastManager } from "../../components/ui/toast";
import { formatEnvironmentQueryError } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { Initial } from "../Initial";
import { useAction } from "../links";
import { Problem } from "../people/parts";
import { configFor, isAdded, type Service, services } from "./services";

/** Well-known services to add in one click, saved the way "Add server" saves one. */
export function PopularServices({
  environmentId,
  servers,
  canSignIn,
  onAdded,
}: {
  environmentId: EnvironmentId;
  /** The environment's servers, by name. */
  servers: Readonly<Record<string, McpServerConfig>>;
  /** Whether the MCP gateway is on, which signs in for every agent. */
  canSignIn: boolean;
  /** Gets the server's name, to start its sign-in. */
  onAdded: (name: string) => void;
}) {
  const m = useMessages();
  const save = useAtomCommand(serverEnvironment.updateSettings, { reportFailure: false });
  const { busy, problem, run } = useAction();
  const add = (service: Service) =>
    void run(async () => {
      const name = suggestMcpServerName(service.name, new Set(Object.keys(servers)));
      const result = await save({
        environmentId,
        input: { patch: { mcpServers: { [name]: configFor(service) } } },
      });
      if (result._tag === "Failure") throw formatEnvironmentQueryError(result.cause, m);
      onAdded(name);
      toastManager.add({ type: "success", title: `Added ${service.name}` });
    });
  return (
    <SettingsSection
      id="popular-services"
      title="Popular services"
      description="Each one is run by the service itself. Every agent in this environment gets what you add, and can do there what you allow when you sign in."
    >
      <div>
        {canSignIn ? null : (
          <p className="border-border/50 border-b px-4 py-2 text-muted-foreground text-xs">
            To sign in here, first turn on the MCP gateway.{" "}
            <InlineButton
              render={
                <Link
                  to="/settings/labs"
                  search={{ machine: environmentId }}
                  hash="mcp-gateway-beta"
                />
              }
            >
              Open Labs
            </InlineButton>
          </p>
        )}
        {problem === null ? null : (
          <div className="px-4 pt-3">
            <Problem>{problem}</Problem>
          </div>
        )}
        <ul aria-label="Popular services" className="grid p-2 md:grid-cols-2">
          {services.map((service) => {
            const added = isAdded(service, servers);
            const { name, about } = service;
            return (
              <li key={name} className="flex items-center gap-3 px-2 py-2">
                <Initial name={name} className="size-8 shrink-0 rounded-[28%]" />
                <div className="min-w-0 flex-1">
                  <p className="font-medium text-sm">{name}</p>
                  <p className="text-muted-foreground text-xs">{about}</p>
                </div>
                {/* Not `disabled`: the keyboard would lose its place when a service was added. */}
                <Button
                  size="sm"
                  variant={added ? "ghost" : "outline"}
                  aria-label={added ? `${name} is added` : `Add ${name}`}
                  aria-disabled={added || busy}
                  onClick={() => (added || busy ? undefined : add(service))}
                >
                  {added ? <CheckIcon aria-hidden /> : <PlusIcon aria-hidden />}
                  {added ? "Added" : "Add"}
                </Button>
              </li>
            );
          })}
        </ul>
      </div>
    </SettingsSection>
  );
}
