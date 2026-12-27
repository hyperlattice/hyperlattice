import { expect, it, vi } from "vite-plus/test";

import { useSignIns } from "../people-state";

const actions: string[] = [];
const origin = (port: number) => `http://localhost:${port}`;
const link = (id: string, port: number, gets = "guest", online = true) => ({
  id,
  origin: origin(port),
  gets,
  online,
});
const environment = (environmentId: string, displayUrl: string | null, phase = "connected") => ({
  environmentId,
  displayUrl,
  connection: { phase },
});

vi.mock("react", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react")>()),
  useRef: (current: unknown) => ({ current }),
  useEffectEvent: (fn: unknown) => fn,
  useEffect: (fn: () => void) => fn(),
}));
vi.mock("../../connection/catalog", () => ({ environmentCatalog: { remove: "remove" } }));
vi.mock("../../connection/onboarding", () => ({ connectPairing: "connect" }));
vi.mock("../../state/entities", () => ({}));
vi.mock("../../state/use-atom-command", () => ({
  useAtomCommand: (command: string) => (id: string) => actions.push(`${command} ${id}`),
}));
vi.mock("../ai/bringDraftsHome", () => ({
  bringDraftsHome: (id: string) => actions.push(`drafts ${id}`),
}));
vi.mock("../links", () => ({
  device: {
    signIn: (id: string) => {
      actions.push(`sign in ${id}`);
      return new Promise(() => {});
    },
  },
  useLinks: () => ({
    links: {
      devices: [
        link("waiting", 47430),
        link("failed", 47431),
        link("offline", 47432, "guest", false),
        link("revoked", 47433, "none"),
        link("duplicate", 47433),
        link("missing", 47434),
      ],
    },
  }),
}));
vi.mock("../../state/environments", () => ({
  useEnvironments: () => ({
    isReady: true,
    environments: [
      environment("waiting", "HTTP://LOCALHOST:47430/path", "reconnecting"),
      environment("duplicate", origin(47430), "error"),
      environment("failed", origin(47431), "error"),
      environment("offline", origin(47432), "error"),
      environment("old", origin(47433)),
      environment("also-old", origin(47433) + "/path"),
      environment("invalid", "bad address"),
      environment("absent", null),
      environment("unlinked", origin(47529)),
      environment("outside", origin(47530)),
    ],
  }),
}));

it("uses first matches, retries after 30 seconds and moves drafts before each removal", () => {
  vi.useFakeTimers();
  try {
    useSignIns();
    const signIns = ["sign in failed", "sign in missing"];
    const cleanup = [
      "drafts old",
      "remove old",
      "drafts also-old",
      "remove also-old",
      "drafts unlinked",
      "remove unlinked",
    ];
    expect(actions.splice(0)).toEqual([...signIns, ...cleanup]);
    for (let tick = 1; tick <= 6; tick++) {
      vi.advanceTimersByTime(5000);
      expect(actions.splice(0)).toEqual(tick === 6 ? [...signIns, ...cleanup] : cleanup);
    }
  } finally {
    vi.useRealTimers();
  }
});
