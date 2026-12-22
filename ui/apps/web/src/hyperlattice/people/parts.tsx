import type { ReactNode } from "react";

import { ProviderInstanceIcon } from "../../components/chat/ProviderInstanceIcon";
import { Checkbox } from "../../components/ui/checkbox";
import { Switch } from "../../components/ui/switch";
import { cn } from "../../lib/utils";
import { useProjects } from "../../state/entities";
import {
  useEnvironmentProvidersIgnoringCheckedAt,
  usePrimaryEnvironmentId,
} from "../../state/environments";
import { type OwnAgent, ownAgents } from "./sharing";

export const Problem = ({ children }: { children: string | null }) =>
  children ? (
    <p role="alert" className="text-destructive-foreground text-sm">
      {children}
    </p>
  ) : null;

export const Hint = ({ children }: { children: ReactNode }) => (
  <p className="text-muted-foreground text-sm">{children}</p>
);

export const TextButton = ({ onClick, children }: { onClick: () => void; children: ReactNode }) => (
  <button
    type="button"
    className="cursor-pointer rounded-sm font-medium text-foreground underline underline-offset-2 outline-none focus-visible:ring-2 focus-visible:ring-ring"
    onClick={onClick}
  >
    {children}
  </button>
);

/** Your agents on this computer. `null` while they are not known. */
export function useOwnAgents(): OwnAgent[] | null {
  const primary = usePrimaryEnvironmentId();
  const providers = useEnvironmentProvidersIgnoringCheckedAt();
  const mine = primary === null ? undefined : providers.get(primary);
  return mine ? ownAgents(mine) : null;
}

/** Turns each of your agents on or off for someone else. */
export function AgentChoices({
  value,
  onChange,
  disabled = false,
}: {
  value: readonly string[];
  onChange: (ids: string[]) => void;
  disabled?: boolean;
}) {
  const agents = useOwnAgents();
  if (agents === null) return <Hint>Looking for your agents…</Hint>;
  if (agents.length === 0) {
    return (
      <Hint>No agent is set up on this computer yet. Add one under Settings → Providers.</Hint>
    );
  }
  // Leaves out agents that are gone, so that they are not on by surprise when they return.
  const on = agents.filter(({ id }) => value.includes(id)).map(({ id }) => id);
  return (
    <ul className="divide-y divide-border/65 rounded-lg border border-border/65">
      {agents.map(({ id, name, account, provider, refusal }) => {
        const checked = on.includes(id);
        // What is on can always be turned off.
        const fixed = refusal !== null && !checked;
        return (
          <li key={id}>
            <label
              className={cn(
                "flex items-center gap-3 px-3 py-2",
                fixed ? "cursor-default" : "cursor-pointer",
              )}
            >
              <ProviderInstanceIcon
                driverKind={provider.driver}
                displayName={name}
                accentColor={provider.accentColor}
                acpRegistryIconUrl={provider.iconUrl}
                className={cn(fixed && "opacity-50")}
              />
              <span className="min-w-0 flex-1">
                <span className={cn("block truncate font-medium text-sm", fixed && "opacity-60")}>
                  {name}
                </span>
                {(refusal ?? account) ? (
                  <span className="block text-muted-foreground text-xs">{refusal ?? account}</span>
                ) : null}
              </span>
              <Switch
                checked={checked}
                disabled={disabled || fixed}
                onCheckedChange={(next) =>
                  onChange(next ? [...on, id] : on.filter((other) => other !== id))
                }
              />
            </label>
          </li>
        );
      })}
    </ul>
  );
}

/** What turning an agent on for someone means. */
export const AgentTerms = ({ any }: { any: boolean }) => (
  <p className="text-muted-foreground text-xs">
    {any
      ? "Uses your plan, and can read files on this computer. Only for people you trust, if your provider allows it."
      : "All off: they only watch."}
  </p>
);

/** Picks from the projects on this computer. */
export function ProjectChoices({
  value,
  onChange,
  disabled = false,
}: {
  value: readonly string[];
  onChange: (ids: string[]) => void;
  disabled?: boolean;
}) {
  const primary = usePrimaryEnvironmentId();
  const projects = useProjects()
    .filter(({ environmentId }) => environmentId === primary)
    .toSorted((a, b) => b.updatedAt.localeCompare(a.updatedAt));
  if (projects.length === 0) return <Hint>Add a project first.</Hint>;
  return (
    <ul className="max-h-40 overflow-y-auto rounded-lg border border-border/65 p-1">
      {projects.map(({ id, title, workspaceRoot }) => (
        <li key={id}>
          <label
            title={workspaceRoot}
            className="flex cursor-pointer items-center gap-2 rounded-md px-2 py-1.5 text-sm hover:bg-accent"
          >
            <Checkbox
              checked={value.includes(id)}
              disabled={disabled}
              onCheckedChange={(on) =>
                onChange(on ? [...value, id] : value.filter((other) => other !== id))
              }
            />
            <span className="min-w-0 flex-1 truncate">{title}</span>
          </label>
        </li>
      ))}
    </ul>
  );
}
