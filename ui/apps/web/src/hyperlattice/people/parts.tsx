import type { ReactNode } from "react";

import { ProviderInstanceIcon } from "../../components/chat/ProviderInstanceIcon";
import { Switch } from "../../components/ui/switch";
import { cn } from "../../lib/utils";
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
export function AgentTerms({ any }: { any: boolean }) {
  return (
    <div className="space-y-2 text-muted-foreground text-xs">
      <p>
        Threads they start run on this computer with your account and count against your limits.
        Your sign-in never leaves this computer. With everything off they can only watch.
      </p>
      {any ? (
        <p>
          Those agents may edit your shared projects without asking, and an agent can read other
          files on this computer. Only turn this on for people you trust.
        </p>
      ) : null}
      <p>
        A provider's terms may not allow others to use a personal subscription. Check them first.
      </p>
    </div>
  );
}
