import type { EnvironmentId, ProjectId, ScopedProjectRef } from "@t3tools/contracts";
import { beforeEach, expect, it, vi } from "vite-plus/test";

const world = vi.hoisted(() => ({ online: true, own: true }));
const project = (environmentId: string, id: string) => ({
  id,
  environmentId,
  title: "lattice",
  workspaceRoot: `/home/${id}`,
  repositoryIdentity: {
    canonicalKey: "github.com/acme/lattice",
    locator: { remoteUrl: "https://github.com/acme/lattice" },
  },
  scripts: [],
  archivedAt: null,
});
const projects = () => [project("sams", "s"), ...(world.own ? [project("mine", "m")] : [])];

vi.mock("../../hooks/useSettings", () => ({
  getClientSettings: () => ({
    sidebarProjectGroupingMode: "repository",
    sidebarProjectGroupingOverrides: {},
  }),
}));
vi.mock("../../state/entities", () => ({
  readProjects: () => projects(),
  readProject: (ref: ScopedProjectRef) => projects().find(({ id }) => id === ref.projectId) ?? null,
}));
vi.mock("../../state/environments", () => ({
  readPrimaryEnvironmentId: () => "mine",
  readEnvironment: (id: string) => ({
    environmentId: id,
    connection: { phase: id === "mine" && !world.online ? "offline" : "connected" },
  }),
}));
vi.mock("../people-state", () => ({
  isLinked: ({ environmentId }: { environmentId: string }) => environmentId === "sams",
  servedBy: () => () => true,
}));
vi.mock("../links", () => ({
  readLinks: () => ({
    person: { id: "roy", name: "Roy" },
    devices: [{ person: { id: "sam", name: "Sam" }, gives: "none", gets: "guest", ai: [] }],
  }),
}));

import { newThreadPlace } from "./owners";

const ref = (environmentId: string, projectId: string): ScopedProjectRef => ({
  environmentId: environmentId as EnvironmentId,
  projectId: projectId as ProjectId,
});
const sams = ref("sams", "s");
const mine = ref("mine", "m");

beforeEach(() => {
  world.online = true;
  world.own = true;
});

it("starts in your own copy when nobody named a machine", () => {
  expect(newThreadPlace(sams)).toEqual(mine);
  expect(newThreadPlace(sams, { branch: null, worktreePath: null })).toEqual(mine);
  expect(newThreadPlace(mine)).toEqual(mine);
});

it("starts on the machine that was named", () => {
  expect(newThreadPlace(sams, { exactProject: true })).toEqual(sams);
  expect(newThreadPlace(sams, { branch: "fix" })).toEqual(sams);
  expect(newThreadPlace(sams, { group: { id: "g" } })).toEqual(sams);
});

it("stays when there is no own copy to use", () => {
  world.online = false;
  expect(newThreadPlace(sams)).toEqual(sams);
  world.own = false;
  expect(newThreadPlace(sams)).toEqual(sams);
});
