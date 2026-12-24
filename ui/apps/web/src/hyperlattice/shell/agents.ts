import {
  DEFAULT_SERVER_SETTINGS,
  type ExecutionEnvironmentPlatformOs,
  type ModelSelection,
  type ProjectId,
  type ServerProvider,
  type ServerSettings,
} from "@t3tools/contracts";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import { providerClients } from "../../components/settings/providerDriverMeta";
import { getProviderStatusKey } from "../../components/settings/providerStatus";
import {
  getOnboardingProviderState,
  quoteProviderBinary,
} from "../../onboarding/providerReadiness.logic";
import {
  getDefaultProviderInstanceModel,
  isProviderInstancePickerReady,
  type ProviderInstanceEntry,
  providerInstanceEntriesFor,
} from "../../providerInstances";

export type StartAgents = {
  ready: readonly ProviderInstanceEntry[];
  /** Installed here, but nobody is signed in to them. */
  signedOut: readonly ProviderInstanceEntry[];
  /** Some may still turn out to be ready. */
  checking: boolean;
};

/** Sorts what the server found on that computer by whether a thread can start with it now. */
export function startAgents(
  providers: readonly ServerProvider[] | undefined,
  settings: ServerSettings = DEFAULT_SERVER_SETTINGS,
  project: ProjectId | null = null,
): StartAgents {
  if (!providers) return { ready: [], signedOut: [], checking: true };
  const on = providerInstanceEntriesFor(providers, settings, project).filter(
    ({ enabled, isAvailable }) => enabled && isAvailable,
  );
  const signedOut = on.filter(
    ({ installed, snapshot }) => installed && snapshot.auth.status === "unauthenticated",
  );
  return {
    ready: on.filter(
      (entry) =>
        entry.installed &&
        !signedOut.includes(entry) &&
        // "neutral" is an agent that can't tell whether it is signed in.
        (isProviderInstancePickerReady(entry) ||
          getProviderStatusKey(entry.snapshot) === "neutral"),
    ),
    signedOut,
    checking: on.some(({ snapshot }) => getOnboardingProviderState(snapshot) === "checking"),
  };
}

/** What a new thread with that agent asks for: the project's own choice, or the last one used. */
export function selectionOf(
  { instanceId, models }: ProviderInstanceEntry,
  providers: readonly ServerProvider[],
  known: readonly (ModelSelection | null | undefined)[],
): ModelSelection | null {
  const before = known.find(
    (selection) =>
      selection?.instanceId === instanceId && models.some(({ slug }) => slug === selection.model),
  );
  if (before) return before;
  const model = getDefaultProviderInstanceModel(providers, instanceId);
  return model ? { instanceId, model } : null;
}

const text = (value: unknown) => (typeof value === "string" ? value : "");

/**
 * How to start the agent's own program in a terminal. `null` if that would not be the same
 * agent: it has no program of its own there, or signs in with another folder than the usual one.
 */
export function commandOf(
  { driverKind, instanceId, installed, isDefault }: ProviderInstanceEntry,
  settings: ServerSettings,
  platform: ExecutionEnvironmentPlatformOs,
): string | null {
  const schema = providerClients.get(driverKind)?.settingsSchema;
  if (!installed || !isDefault || !schema) return null;
  // Agents' settings need no services to be read, which their shared type leaves open.
  const decoded = Schema.decodeUnknownOption(schema as typeof schema & Schema.Decoder<unknown>)(
    settings.providerInstances[instanceId]?.config ?? {},
  );
  if (Option.isNone(decoded)) return null;
  const { binaryPath, homePath, shadowHomePath, serverUrl, setupMode } = decoded.value as Record<
    string,
    unknown
  >;
  const program = text(binaryPath);
  if (!program || text(homePath) || text(shadowHomePath) || text(serverUrl)) return null;
  if (setupMode === "managed") return null;
  return quoteProviderBinary(program, program, platform);
}
