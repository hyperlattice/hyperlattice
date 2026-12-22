/** What a guest learns about this server: enough to start a thread, and nothing about its owner. */
import {
  DEFAULT_SERVER_SETTINGS,
  type ExecutionEnvironmentCapabilities,
  type RuntimeMode,
  type ServerConfig,
  type ServerConfigStreamEvent,
  type ServerProvider,
} from "@t3tools/contracts";
import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";
import * as Struct from "effect/Struct";

import { CurrentGuest, forGuests, type Guest } from "./guest.ts";

/** Guests get at most these. See `limited` in guest.ts. */
const MODES: ReadonlyArray<RuntimeMode> = ["approval-required", "auto-accept-edits"];
/** Paths must not be empty, but a guest has no use for them. */
const NO_PATH = ".";
/** The interface hides what is off here. guest.ts refuses it either way. */
const NOT_FOR_GUESTS = {
  pullRequests: false,
  pullRequestChecks: false,
  issues: false,
  sideChats: false,
  storageCleanup: false,
  storageCleanupRun: false,
  databaseStorage: false,
  threadForceStop: false,
  hostPressure: false,
  usageLimitSources: false,
  threadPullRequests: false,
  threadPullRequestWatch: false,
  peerLinks: false,
  threadGroups: false,
  serverBrowser: false,
} satisfies Partial<ExecutionEnvironmentCapabilities>;

const provider = (from: ServerProvider): ServerProvider => ({
  ...Struct.pick(from, [
    "instanceId",
    "driver",
    "displayName",
    "accentColor",
    "iconUrl",
    "badgeLabel",
    "showInteractionModeToggle",
    "reportsContextWindow",
    "supportsConversationRollback",
    "enabled",
    "installed",
    "version",
    "status",
    "checkedAt",
    "availability",
    "models",
    "subProviders",
  ]),
  supportedRuntimeModes: MODES.filter(
    (mode) => from.supportedRuntimeModes === undefined || from.supportedRuntimeModes.includes(mode),
  ),
  auth: { status: from.auth.status },
  slashCommands: [],
  skills: [],
});

/** What the guest may run. An empty list means that it can only watch. */
const providers = (from: ReadonlyArray<ServerProvider>, ai: ReadonlySet<string>) =>
  from
    .filter(
      ({ enabled, driver, instanceId }) => enabled && forGuests(driver) && ai.has(instanceId),
    )
    .map(provider);

const limitedConfig = (from: ServerConfig, ai: ReadonlySet<string>): ServerConfig => ({
  ...Struct.pick(from, [
    "auth",
    "shellResumeCompletionMarker",
    "threadLinkMetadata",
    "threadResumeCompletionMarker",
    "threadSnapshotPagination",
    "threadFind",
    "threadFindProgressive",
    "threadFindServerSkills",
    "serverTime",
  ]),
  environment: {
    ...from.environment,
    capabilities: { ...from.environment.capabilities, ...NOT_FOR_GUESTS },
  },
  cwd: NO_PATH,
  keybindingsConfigPath: NO_PATH,
  keybindings: [],
  issues: [],
  providers: providers(from.providers, ai),
  availableEditors: [],
  observability: {
    logsDirectoryPath: NO_PATH,
    localTracingEnabled: false,
    otlpTracesEnabled: false,
    otlpMetricsEnabled: false,
    otlpLogsEnabled: false,
  },
  settings: DEFAULT_SERVER_SETTINGS,
});

export const configFor = (config: ServerConfig) =>
  Effect.map(CurrentGuest, (guest) => (guest === null ? config : limitedConfig(config, guest.ai())));

/**
 * Expects the events of a client that asked for no compact encoding. When the owner changes what the guest may run, the
 * daemon hangs up, and the guest's next connection starts with a new snapshot.
 */
export const guestConfigEvents = <E, R>(
  events: Stream.Stream<ServerConfigStreamEvent, E, R>,
  guest: Pick<Guest, "ai">,
) =>
  events.pipe(
    Stream.map((event): ReadonlyArray<ServerConfigStreamEvent> => {
      switch (event.type) {
        case "snapshot":
          return [{ ...event, config: limitedConfig(event.config, guest.ai()) }];
        case "providerStatuses":
          return [
            { ...event, payload: { providers: providers(event.payload.providers, guest.ai()) } },
          ];
        default:
          return [];
      }
    }),
    Stream.flattenIterable,
  );
