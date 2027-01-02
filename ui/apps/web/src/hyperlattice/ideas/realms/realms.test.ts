import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { projectKey } from "../persist";

const KEY = "hyperlattice:realms:v1";
const kept = new Map<string, string>();
const storage = {
  getItem: (key: string) => kept.get(key) ?? null,
  setItem: (key: string, value: string) => void kept.set(key, value),
};

const load = () => {
  vi.resetModules();
  return import("./realms");
};

const work = projectKey("env", "work-app");
const home = projectKey("env", "home-app");
const oss = projectKey("env", "oss-app");
const extra = projectKey("env", "loose");

beforeEach(() => {
  kept.clear();
  vi.stubGlobal("window", new EventTarget());
  vi.stubGlobal("localStorage", storage);
});
afterEach(() => vi.unstubAllGlobals());

describe("realms store", () => {
  it("starts with work, personal and open source, and all projects selected", async () => {
    const realms = await load();
    expect(realms.listRealms().map(({ id }) => id)).toEqual(["work", "personal", "open-source"]);
    expect(realms.selectedRealm()).toBeNull();
    expect(realms.getSnapshot().selectedRealmId).toBeNull();
  });

  it("keeps the chosen realm and assignments after a reload", async () => {
    const first = await load();
    first.assignProject(work, "work");
    first.assignProject(home, "personal");
    first.setSelectedRealm("work");
    expect(kept.get(KEY)).toContain("work-app");

    const again = await load();
    expect(again.selectedRealm()?.id).toBe("work");
    expect(again.realmOf(work)?.id).toBe("work");
    expect(again.realmOf(home)?.name).toBe("Personal");
    expect(again.projectInSelectedRealm(work)).toBe(true);
    expect(again.projectInSelectedRealm(home)).toBe(false);
  });

  it("falls back when what was stored cannot be read", async () => {
    for (const bad of ["{", "null", "[]", '"work"', "7"]) {
      kept.set(KEY, bad);
      const realms = await load();
      expect(realms.listRealms()).toHaveLength(3);
      expect(realms.selectedRealm()).toBeNull();
      expect(realms.realmOf(work)).toBeNull();
    }
  });

  it("assigns a project to a realm and can clear it", async () => {
    const realms = await load();
    realms.assignProject(work, "work");
    expect(realms.realmOf(work)?.id).toBe("work");
    realms.assignProject(work, "personal");
    expect(realms.realmOf(work)?.id).toBe("personal");
    realms.assignProject(work, null);
    expect(realms.realmOf(work)).toBeNull();
    realms.assignProject(work, "missing");
    expect(realms.realmOf(work)).toBeNull();
  });

  it("preserves changes persisted by another window before its storage event", async () => {
    const first = await load();
    const unsubscribe = first.subscribe(() => {});
    try {
      first.assignProject(work, "work");
      const second = await load();
      second.assignProject(home, "personal");
      second.createRealm("Client");
      first.setSelectedRealm("work");
      expect(first.realmOf(work)?.id).toBe("work");
      expect(first.realmOf(home)?.id).toBe("personal");
      expect(first.listRealms().some(({ id }) => id === "client")).toBe(true);
      expect(first.selectedRealm()?.id).toBe("work");

      // The later intentional change to the same project wins, without
      // discarding the independently persisted project or selected realm.
      second.assignProject(work, "open-source");
      const reloaded = await load();
      expect(reloaded.realmOf(work)?.id).toBe("open-source");
      expect(reloaded.realmOf(home)?.id).toBe("personal");
      expect(reloaded.selectedRealm()?.id).toBe("work");
    } finally {
      unsubscribe();
    }
  });

  it("does not undo a stale assignment over another window's changes", async () => {
    const first = await load();
    const unsubscribe = first.subscribe(() => {});
    try {
      const assignment = first.assignProjects([work], "work")!;
      const second = await load();
      second.assignProject(home, "personal");
      first.undoAssignment(assignment);
      const reloaded = await load();
      expect(reloaded.realmOf(work)?.id).toBe("work");
      expect(reloaded.realmOf(home)?.id).toBe("personal");
    } finally {
      unsubscribe();
    }
  });

  it("still permits undo when the persisted snapshot has not changed", async () => {
    const realms = await load();
    const assignment = realms.assignProjects([work], "work")!;
    const snapshot = realms.getSnapshot();
    expect(realms.getSnapshot()).toBe(snapshot);
    realms.undoAssignment(assignment);
    expect(realms.realmOf(work)).toBeNull();
  });

  it("refreshes after subscribing when changes happened while unsubscribed", async () => {
    const first = await load();
    expect(first.realmOf(work)).toBeNull();
    const second = await load();
    second.assignProject(work, "work");
    const unsubscribe = first.subscribe(() => {});
    try {
      expect(first.realmOf(work)?.id).toBe("work");
    } finally {
      unsubscribe();
    }
  });

  it("keeps an in-memory choice if storage is full and preserves an unreadable store", async () => {
    const realms = await load();
    realms.assignProject(work, "work");
    const persisted = kept.get(KEY);
    const failedWrite = vi.spyOn(storage, "setItem").mockImplementationOnce(() => {
      throw new Error("quota");
    });
    try {
      realms.setSelectedRealm("work");
      expect(realms.selectedRealm()?.id).toBe("work");
      expect(kept.get(KEY)).toBe(persisted);
    } finally {
      failedWrite.mockRestore();
    }

    const failedRead = vi.spyOn(storage, "getItem").mockImplementationOnce(() => {
      throw new Error("unavailable");
    });
    try {
      realms.assignProject(home, "personal");
      expect(kept.get(KEY)).toBe(persisted);
    } finally {
      failedRead.mockRestore();
    }
    expect(realms.realmOf(work)?.id).toBe("work");
    expect(realms.realmOf(home)).toBeNull();
  });

  it("shows every project while all projects is selected", async () => {
    const realms = await load();
    realms.assignProject(work, "work");
    realms.assignProject(home, "personal");
    realms.setSelectedRealm(null);
    for (const key of [work, home, oss, extra]) {
      expect(realms.projectInSelectedRealm(key)).toBe(true);
    }
  });

  it("adds, renames and deletes extra realms only", async () => {
    const realms = await load();
    const created = realms.createRealm(" Client ");
    expect(created).toEqual({ id: "client", name: "Client" });
    expect(realms.renameRealm("client", "Clients")).toBe(true);
    expect(realms.listRealms().find(({ id }) => id === "client")?.name).toBe("Clients");
    realms.assignProject(extra, "client");
    realms.setSelectedRealm("client");
    expect(realms.deleteRealm("work")).toBe(false);
    expect(realms.deleteRealm("client")).toBe(true);
    expect(realms.listRealms().some(({ id }) => id === "client")).toBe(false);
    expect(realms.realmOf(extra)).toBeNull();
    expect(realms.selectedRealm()).toBeNull();
  });
});

describe("realm filter", () => {
  it("keeps every project and group when all projects is selected", async () => {
    const realms = await load();
    const { filterByRealm } = await import("./useRealmFilter");
    realms.assignProject(work, "work");
    realms.setSelectedRealm(null);
    const projects = [
      { environmentId: "env", projectId: "work-app" },
      { environmentId: "env", id: "home-app" },
      { environmentId: "env", projectId: "loose" },
    ];
    expect(filterByRealm(projects)).toEqual(projects);
    const groups = [
      {
        environmentId: "env",
        id: "repo",
        memberProjectRefs: [
          { environmentId: "env", projectId: "work-app" },
          { environmentId: "env", projectId: "home-app" },
        ],
      },
    ];
    expect(filterByRealm(groups)).toEqual(groups);
  });

  it("keeps only the chosen realm", async () => {
    const realms = await load();
    const { filterByRealm } = await import("./useRealmFilter");
    realms.assignProject(work, "work");
    realms.assignProject(home, "personal");
    realms.assignProject(oss, "open-source");
    realms.setSelectedRealm("work");
    expect(
      filterByRealm([
        { environmentId: "env", projectId: "work-app" },
        { environmentId: "env", id: "home-app" },
        { environmentId: "env", projectId: "oss-app" },
        { environmentId: "env", projectId: "loose" },
      ]),
    ).toEqual([{ environmentId: "env", projectId: "work-app" }]);
    expect(
      filterByRealm([
        {
          environmentId: "env",
          id: "mixed",
          memberProjectRefs: [
            { environmentId: "env", projectId: "work-app" },
            { environmentId: "env", projectId: "home-app" },
          ],
        },
        {
          environmentId: "env",
          id: "home",
          memberProjectRefs: [{ environmentId: "env", projectId: "home-app" }],
        },
      ]).map(({ id }) => id),
    ).toEqual(["mixed"]);
  });
});
