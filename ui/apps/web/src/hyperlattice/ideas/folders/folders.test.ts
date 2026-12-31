import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { projectKey } from "../persist";
import {
  folderNeedsAttention,
  layoutFolderTree,
  needingThreadsForFolder,
  threadNeedsYou,
  type AttentionThread,
} from "./folderAttention";
import {
  createFolder,
  deleteFolder,
  folderIdForProject,
  FOLDERS_STORAGE_KEY,
  getFolders,
  loadFolders,
  moveProjectToFolder,
  parseFolders,
  removeProjectFromFolder,
  renameFolder,
  resetFoldersCache,
  saveFolders,
  setFolders,
  toggleFolderCollapsed,
  unfiledKeys,
  type Folder,
} from "./folders";

const kept = new Map<string, string>();
vi.stubGlobal("localStorage", {
  getItem: (key: string) => kept.get(key) ?? null,
  setItem: (key: string, value: string) => void kept.set(key, value),
});

beforeEach(() => {
  kept.clear();
  resetFoldersCache();
});
afterEach(() => {
  kept.clear();
  resetFoldersCache();
});

const shop = (): Folder[] =>
  createFolder([], "Shop").map((folder) => ({
    ...folder,
    projectKeys: [projectKey("here", "backend"), projectKey("here", "payments-api")],
  }));

const thread = (rest: Partial<AttentionThread> & Pick<AttentionThread, "title">): AttentionThread => ({
  id: "thread",
  environmentId: "here",
  projectId: "backend",
  hasPendingApprovals: false,
  hasPendingUserInput: false,
  pendingGuestMessageCount: 0,
  latestRun: { status: "completed", completedAt: "2026-12-30T12:00:00.000Z" },
  lastVisitedAt: "2026-12-30T13:00:00.000Z",
  runtime: { status: "idle" },
  ...rest,
});

describe("folders", () => {
  it("creates, renames, and deletes a folder", () => {
    const created = createFolder([], "  Shop  ");
    expect(created).toHaveLength(1);
    expect(created[0]?.name).toBe("Shop");
    expect(created[0]?.collapsed).toBe(false);
    expect(created[0]?.projectKeys).toEqual([]);
    const renamed = renameFolder(created, created[0]!.id, "Store");
    expect(renamed[0]?.name).toBe("Store");
    expect(deleteFolder(renamed, renamed[0]!.id)).toEqual([]);
    expect(createFolder([], "   ")).toEqual([]);
  });

  it("keeps a project in at most one folder", () => {
    let folders = createFolder(createFolder([], "Shop"), "Work");
    const shopId = folders[0]!.id;
    const workId = folders[1]!.id;
    const backend = projectKey("here", "backend");
    folders = moveProjectToFolder(folders, backend, shopId);
    folders = moveProjectToFolder(folders, backend, workId);
    expect(folderIdForProject(folders, backend)).toBe(workId);
    expect(folders[0]?.projectKeys).toEqual([]);
    expect(folders[1]?.projectKeys).toEqual([backend]);
    folders = removeProjectFromFolder(folders, backend);
    expect(folderIdForProject(folders, backend)).toBeNull();
    expect(unfiledKeys(folders, [backend, projectKey("here", "site")])).toEqual([
      backend,
      projectKey("here", "site"),
    ]);
  });

  it("toggles collapse without dropping projects", () => {
    const folders = shop();
    const closed = toggleFolderCollapsed(folders, folders[0]!.id);
    expect(closed[0]?.collapsed).toBe(true);
    expect(closed[0]?.projectKeys).toEqual(folders[0]?.projectKeys);
    expect(toggleFolderCollapsed(closed, closed[0]!.id)[0]?.collapsed).toBe(false);
  });

  it("reads and writes hyperlattice:folders:v1", () => {
    const folders = shop();
    saveFolders(folders);
    expect(kept.get(FOLDERS_STORAGE_KEY)).toBe(JSON.stringify(folders));
    expect(loadFolders()).toEqual(folders);
    kept.set(FOLDERS_STORAGE_KEY, "{broken");
    expect(loadFolders()).toEqual([]);
    expect(parseFolders([{ id: "a", name: "Shop", collapsed: true, projectKeys: ["here/backend", "here/backend"] }])).toEqual([
      { id: "a", name: "Shop", collapsed: true, projectKeys: ["here/backend"] },
    ]);
    expect(
      parseFolders([
        { id: "a", name: "Shop", collapsed: false, projectKeys: ["here/backend"] },
        { id: "b", name: "Work", collapsed: false, projectKeys: ["here/backend", "here/site"] },
      ]),
    ).toEqual([
      { id: "a", name: "Shop", collapsed: false, projectKeys: ["here/backend"] },
      { id: "b", name: "Work", collapsed: false, projectKeys: ["here/site"] },
    ]);
  });

  it("notifies the in-memory snapshot after a save", () => {
    const folders = setFolders(shop());
    expect(getFolders()).toEqual(folders);
    expect(loadFolders()).toEqual(folders);
  });
});

describe("folder attention", () => {
  it("treats request, failure, and unseen completion as needing the user", () => {
    expect(threadNeedsYou(thread({ title: "Approve", hasPendingApprovals: true }))).toBe(true);
    expect(threadNeedsYou(thread({ title: "Ask", hasPendingUserInput: true }))).toBe(true);
    expect(threadNeedsYou(thread({ title: "Guest", pendingGuestMessageCount: 2 }))).toBe(true);
    expect(
      threadNeedsYou(
        thread({
          title: "Retry failed pay",
          latestRun: { status: "failed", completedAt: "2026-12-30T14:00:00.000Z" },
          lastVisitedAt: "2026-12-30T13:00:00.000Z",
          runtime: { status: "failed" },
        }),
      ),
    ).toBe(true);
    expect(
      threadNeedsYou(
        thread({
          title: "Rotate the webhook",
          latestRun: { status: "completed", completedAt: "2026-12-30T14:00:00.000Z" },
          lastVisitedAt: "2026-12-30T13:00:00.000Z",
        }),
      ),
    ).toBe(true);
    expect(threadNeedsYou(thread({ title: "Idle" }))).toBe(false);
    expect(
      threadNeedsYou(
        thread({
          title: "Seen fail",
          latestRun: { status: "failed", completedAt: "2026-12-30T12:00:00.000Z" },
          lastVisitedAt: "2026-12-30T13:00:00.000Z",
          runtime: { status: "failed" },
        }),
      ),
    ).toBe(false);
  });

  it("marks a collapsed folder when a contained thread needs you", () => {
    const opened = shop();
    const folder = { ...toggleFolderCollapsed(opened, opened[0]!.id)[0]!, collapsed: true };
    const needing = thread({
      title: "Rotate the webhook",
      hasPendingUserInput: true,
    });
    const other = thread({
      title: "Elsewhere",
      projectId: "site",
      hasPendingApprovals: true,
    });
    expect(folder.collapsed).toBe(true);
    expect(folderNeedsAttention(folder, [needing, other])).toBe(true);
    expect(needingThreadsForFolder(folder, [needing, other]).map((row) => row.title)).toEqual([
      "Rotate the webhook",
    ]);
    expect(folderNeedsAttention(folder, [thread({ title: "Idle" }), other])).toBe(false);
  });

  it("keeps duplicate titles distinct and skips archived, deleted and hidden projects", () => {
    const first = thread({ id: "1", title: "Fix", hasPendingApprovals: true });
    const second = { ...first, id: "2" };
    const [row] = layoutFolderTree(shop(), [{ key: "here/backend", name: "Backend" }], [
      first,
      { ...first, archivedAt: "2026-12-30" },
      { ...first, deletedAt: "2026-12-30" },
      { ...first, projectId: "payments-api" },
      second,
    ]);
    if (row?.kind !== "folder") throw new Error("Expected folder");
    expect(row.needing).toEqual([first, second]);
    expect(row.threadsByProject.get("here/backend")).toEqual([first, second]);
  });

  it("lists folders, then unfiled projects", () => {
    const folders = shop();
    const layout = layoutFolderTree(
      folders,
      [
        { key: projectKey("here", "backend"), name: "Backend" },
        { key: projectKey("here", "payments-api"), name: "payments-api" },
        { key: projectKey("here", "site"), name: "site" },
      ],
      [thread({ title: "Retry failed pay", hasPendingApprovals: true })],
    );
    expect(layout[0]).toMatchObject({
      kind: "folder",
      needsAttention: true,
      projects: [{ name: "Backend" }, { name: "payments-api" }],
    });
    expect(layout[1]).toEqual({ kind: "unfiled", project: { key: projectKey("here", "site"), name: "site" } });
  });
});
