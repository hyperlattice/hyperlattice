import { derivePhysicalProjectKey } from "@t3tools/client-runtime/state/project-grouping";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import type { ScopedThreadRef } from "@t3tools/contracts";
import { ChevronDownIcon, FolderIcon } from "lucide-react";
import { useId, useMemo, useRef, useState, useSyncExternalStore } from "react";

import { useSnoozeWakeClock } from "../../components/Sidebar.logic";
import { useLocalStorage } from "../../hooks/useLocalStorage";
import type { SidebarProjectSnapshot } from "../../sidebarProjectGrouping";
import type { Project } from "../../types";
import { BotsShelf } from "./bots";
import {
  type Folder,
  FolderTree,
  type FolderTreeProject,
  getFolders,
  layoutFolderTree,
  setAllFoldersCollapsedAndSave,
  subscribeFolders,
  threadProjectKey,
} from "./folders";
import { labelProjects } from "./folders/projectLabels";
import { InboxButton, InboxList, useInboxGroups } from "./inbox";
import { empty as emptyLater, key as laterKey, schema as laterSchema } from "./inbox/laterStorage";
import { RealmsMenu, useRealms } from "./realms";
import { projectKey, readJson, writeJson } from "./persist";

const FOLDERS_OPEN_KEY = "hyperlattice:sidebar-folders-open:v1";

type ProjectLookup = ReadonlyMap<string, Project>;

// Keep the logical key for ordering, but only offer visible checkouts as targets.
function narrowGroups(
  groups: readonly SidebarProjectSnapshot[],
  projects: ProjectLookup,
  includes: (key: string) => boolean,
): SidebarProjectSnapshot[] {
  return groups.flatMap((group) => {
    // Several IDs can share one checkout. The stored member is only its preferred ID.
    const memberProjectRefs = group.memberProjectRefs.filter((ref) =>
      includes(projectKey(ref.environmentId, ref.projectId)),
    );
    if (!memberProjectRefs.length) return [];
    if (memberProjectRefs.length === group.memberProjectRefs.length) return [group];
    const replacements = new Map<string, Project>();
    for (const ref of memberProjectRefs) {
      const project = projects.get(`${ref.environmentId}:${ref.projectId}`);
      if (!project) continue;
      const key = derivePhysicalProjectKey(project);
      if (!replacements.has(key) || replacements.get(key)?.archivedAt != null) {
        replacements.set(key, project);
      }
    }
    const members = group.memberProjects.flatMap((member) => {
      if (includes(projectKey(member.environmentId, member.id))) return [member];
      const replacement = replacements.get(member.physicalProjectKey);
      return replacement ? [{ ...member, ...replacement }] : [];
    });
    if (!members.length) return [];
    const representative =
      members.find((p) => p.environmentId === group.environmentId && p.id === group.id) ??
      members.find((p) => p.archivedAt == null) ??
      members[0]!;
    return [
      {
        ...group,
        ...representative,
        groupedProjectCount: members.length,
        memberProjects: members,
        memberProjectRefs,
        pinned: members.some((p) => p.pinnedAt != null),
        archived: members.every((p) => p.archivedAt != null),
      },
    ];
  });
}

export function useRealmProjects(groups: readonly SidebarProjectSnapshot[], projects: ProjectLookup) {
  const { selectedRealmId, projectRealm } = useRealms();
  const realmProjectGroups = useMemo(
    () =>
      selectedRealmId === null
        ? groups
        : narrowGroups(groups, projects, (key) => projectRealm[key] === selectedRealmId),
    [groups, projects, selectedRealmId, projectRealm],
  );
  return { selectedRealmId, realmProjectGroups };
}

function projectKeys(groups: readonly SidebarProjectSnapshot[]) {
  return new Set(
    groups.flatMap((group) =>
      group.memberProjectRefs.map((ref) => `${ref.environmentId}:${ref.projectId}`),
    ),
  );
}

export function useSidebarIdeaScope(
  groups: readonly SidebarProjectSnapshot[],
  projects: ProjectLookup,
  chosenKeys: ReadonlySet<string> | null,
  realmSelected: boolean,
  threads: readonly EnvironmentThreadShell[],
) {
  const folders = useSyncExternalStore(subscribeFolders, getFolders, getFolders);
  const hidden = useMemo(
    () => new Set(folders.flatMap((folder) => (folder.collapsed ? folder.projectKeys : []))),
    [folders],
  );
  // Closed folders retain attention previews, even though their rows disappear from the list.
  const folderKeys = useMemo(
    () => chosenKeys ?? (realmSelected ? projectKeys(groups) : null),
    [chosenKeys, realmSelected, groups],
  );
  const folderThreads = useMemo(
    () =>
      folderKeys === null
        ? threads
        : threads.filter((t) => folderKeys.has(`${t.environmentId}:${t.projectId}`)),
    [threads, folderKeys],
  );
  const listedGroups = useMemo(() => {
    if (!hidden.size) return groups;
    const affected = groups.some((group) =>
      group.memberProjectRefs.some((ref) => hidden.has(projectKey(ref.environmentId, ref.projectId))),
    );
    return affected ? narrowGroups(groups, projects, (key) => !hidden.has(key)) : groups;
  }, [groups, projects, hidden]);
  // Empty sets exclude every checkout. Only null means unrestricted.
  const scopedProjectKeys = useMemo(
    () => (listedGroups === groups ? folderKeys : projectKeys(listedGroups)),
    [groups, listedGroups, folderKeys],
  );
  const listedThreads = useMemo(
    () =>
      scopedProjectKeys && scopedProjectKeys !== folderKeys
        ? folderThreads.filter((t) => scopedProjectKeys.has(`${t.environmentId}:${t.projectId}`))
        : folderThreads,
    [folderThreads, folderKeys, scopedProjectKeys],
  );
  return { folders, folderKeys, folderThreads, listedGroups, listedThreads, scopedProjectKeys };
}

function HiddenAttentionCount({
  folders,
  projects,
  hiddenProjects,
  threads,
}: {
  folders: readonly Folder[];
  projects: readonly FolderTreeProject[];
  hiddenProjects: ReadonlySet<string>;
  threads: readonly EnvironmentThreadShell[];
}) {
  const [later] = useLocalStorage(laterKey, emptyLater, laterSchema);
  const hiddenThreads = useMemo(
    () => threads.filter((thread) => hiddenProjects.has(threadProjectKey(thread))),
    [threads, hiddenProjects],
  );
  const wake = useSnoozeWakeClock(hiddenThreads);
  const count = useMemo(() => {
    const rows = layoutFolderTree(
      folders.filter((folder) => folder.collapsed),
      projects,
      hiddenThreads,
      { later, now: new Date(Math.max(wake, Date.now())).toISOString() },
    );
    return rows.reduce((sum, row) => sum + (row.kind === "folder" ? row.needing.length : 0), 0);
  }, [folders, projects, hiddenThreads, later, wake]);

  return count > 0 ? (
    <span className="min-w-4 rounded-full bg-warning px-1 text-center text-2xs font-semibold text-black tabular-nums">
      {count}
      <span className="sr-only"> hidden threads need attention</span>
    </span>
  ) : null;
}

/** Realms, inbox, bots, and virtual folders above the thread list. */
export function SidebarIdeas({
  projects,
  environmentLabels,
  folders,
  folderKeys,
  folderThreads,
  threads,
  currentProjectKey,
  onOpenThread,
}: {
  projects: readonly Project[];
  environmentLabels: ReadonlyMap<Project["environmentId"], string>;
  folders: readonly Folder[];
  folderKeys: ReadonlySet<string> | null;
  folderThreads: readonly EnvironmentThreadShell[];
  threads: readonly EnvironmentThreadShell[];
  currentProjectKey?: string | undefined;
  onOpenThread: (thread: ScopedThreadRef) => void;
}) {
  const [inboxOpen, setInboxOpen] = useState(false);
  const [foldersOpen, setFoldersOpen] = useState(() =>
    readJson<boolean>(FOLDERS_OPEN_KEY, false, (value) => (typeof value === "boolean" ? value : null)),
  );
  const foldersId = useId();
  const foldersButton = useRef<HTMLButtonElement>(null);
  const inboxId = useId();
  const inboxButton = useRef<HTMLButtonElement>(null);
  const groups = useInboxGroups(threads);
  const permittedProjects = useMemo(
    () =>
      projects.map(({ environmentId, id, title, workspaceRoot }) => ({
        environmentId,
        id,
        title,
        workspaceRoot,
        environmentLabel: environmentLabels.get(environmentId)?.trim() ?? "",
      })),
    [projects, environmentLabels],
  );
  const folderProjects = useMemo(
    () =>
      labelProjects(
        permittedProjects.flatMap(({ environmentId, id, title, ...context }) => {
          if (folderKeys && !folderKeys.has(`${environmentId}:${id}`)) return [];
          return [{ key: projectKey(environmentId, id), name: title, ...context }];
        }),
      ),
    [permittedProjects, folderKeys],
  );

  const projectNames = useMemo(
    () => new Map(inboxOpen ? folderProjects.map(({ key, name }) => [key, name] as const) : []),
    [inboxOpen, folderProjects],
  );
  const hiddenProjects = useMemo(() => {
    const keys = new Set(folders.flatMap((folder) => (folder.collapsed ? folder.projectKeys : [])));
    if (!keys.size) return keys;
    return new Set(folderProjects.filter(({ key }) => keys.has(key)).map(({ key }) => key));
  }, [folders, folderProjects]);

  return (
    <div className="flex max-h-[40dvh] flex-col gap-1 overflow-y-auto pb-1" data-hyperlattice-ideas="">
      <div className="px-(--sidebar-content-inset)">
        <RealmsMenu
          projects={permittedProjects}
          className="w-full"
          {...(currentProjectKey ? { projectKey: currentProjectKey } : {})}
        />
      </div>
      <InboxButton
        buttonRef={inboxButton}
        controls={inboxId}
        count={groups["needs-input"].length + groups["to-review"].length}
        active={inboxOpen}
        onClick={() => setInboxOpen((open) => !open)}
      />
      <div id={inboxId} hidden={!inboxOpen} className="px-(--sidebar-content-inset)">
        {inboxOpen ? (
          <InboxList
            groups={groups}
            projectNames={projectNames}
            onOpenThread={onOpenThread}
            onClose={() => {
              setInboxOpen(false);
              inboxButton.current?.focus();
            }}
          />
        ) : null}
      </div>
      <BotsShelf threads={threads} onOpen={onOpenThread} />
      {folderProjects.length > 0 ? (
        <div className="px-(--sidebar-content-inset)">
          <div className="flex items-center gap-1">
            <button
              ref={foldersButton}
              type="button"
              aria-expanded={foldersOpen}
              aria-controls={foldersId}
              onClick={() => {
                setFoldersOpen(!foldersOpen);
                writeJson(FOLDERS_OPEN_KEY, !foldersOpen);
              }}
              className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-lg px-2 text-left text-sm hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
            >
              <FolderIcon aria-hidden className="mx-0.5 size-4 shrink-0 text-(--sidebar-icon-color)" />
              <span className="flex-1 truncate text-sidebar-foreground">
                {folders.length > 0 || foldersOpen ? "Folders" : "Create a folder"}
              </span>
              {!foldersOpen && hiddenProjects.size > 0 ? (
                <HiddenAttentionCount
                  folders={folders}
                  projects={folderProjects}
                  hiddenProjects={hiddenProjects}
                  threads={folderThreads}
                />
              ) : null}
              <ChevronDownIcon aria-hidden className={foldersOpen ? "size-3" : "size-3 -rotate-90"} />
            </button>
            {hiddenProjects.size > 0 ? (
              <button
                type="button"
                title="Expand folders containing hidden projects in this view, including shared folders"
                className="shrink-0 rounded-md px-2 py-1 text-xs text-sidebar-muted-foreground hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring"
                onClick={() => {
                  foldersButton.current?.focus();
                  setAllFoldersCollapsedAndSave(false, hiddenProjects);
                }}
              >
                Show {hiddenProjects.size} hidden
                <span className="sr-only"> projects in this view by expanding their folders, including shared folders</span>
              </button>
            ) : null}
          </div>
          <div id={foldersId} hidden={!foldersOpen}>
            {foldersOpen ? (
              <FolderTree
                showExpandedThreads={false}
                projects={folderProjects}
                threads={folderThreads}
                renderThread={(thread) => (
                  <button
                    type="button"
                    className="w-full truncate text-left text-xs text-sidebar-muted-foreground hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                    onClick={() => onOpenThread({ environmentId: thread.environmentId, threadId: thread.id })}
                  >
                    {thread.title?.trim() || "Untitled thread"}
                  </button>
                )}
              />
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}
