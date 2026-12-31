import {
  ChevronDownIcon,
  ChevronsDownUpIcon,
  ChevronsUpDownIcon,
  EllipsisIcon,
  FolderIcon,
  PlusIcon,
  SearchIcon,
  XIcon,
} from "lucide-react";
import { useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";

import { useSnoozeWakeClock } from "../../../components/Sidebar.logic";
import { Button } from "../../../components/ui/button";
import { Input } from "../../../components/ui/input";
import { Popover, PopoverPopup, PopoverTrigger } from "../../../components/ui/popover";
import { useLocalStorage } from "../../../hooks/useLocalStorage";
import { cn } from "../../../lib/utils";
import { empty as emptyLater, key as laterKey, schema as laterSchema } from "../inbox/laterStorage";
import {
  type AttentionThread,
  layoutFolderTree,
  threadProjectKey,
  type FolderTreeProject,
} from "./folderAttention";
import {
  createFolderAndSave,
  deleteFolderAndSave,
  folderInScope,
  folderUndoLabel,
  renameFolderAndSave,
  getFolders,
  moveFolderAndSave,
  moveProjectToFolderAndSave,
  removeProjectFromFolderAndSave,
  setAllFoldersCollapsedAndSave,
  subscribeFolders,
  toggleFolderCollapsedAndSave,
  undoFolderChange,
  type Folder,
} from "./folders";

export type FolderTreeProps<P extends FolderTreeProject, T extends AttentionThread> = {
  readonly projects: readonly P[];
  readonly threads: readonly T[];
  /** When omitted, the tree reads and writes the persisted folder list. */
  readonly folders?: readonly Folder[];
  readonly onToggleFolder?: (id: string) => void;
  readonly onMoveFolder?: (id: string, offset: -1 | 1) => void;
  readonly onSetAllFoldersCollapsed?: (collapsed: boolean, projectKeys: ReadonlySet<string>) => void;
  readonly onCreateFolder?: (name: string) => void;
  readonly onRenameFolder?: (id: string, name: string) => void;
  readonly onDeleteFolder?: (id: string) => void;
  readonly onMoveProject?: (projectKey: string, folderId: string | null) => void;
  readonly renderProject?: (project: P) => ReactNode;
  readonly renderThread?: (thread: T) => ReactNode;
  /** The main sidebar already lists threads from expanded folders. */
  readonly showExpandedThreads?: boolean;
  readonly className?: string;
};

function defaultProject(project: FolderTreeProject) {
  return (
    <span title={project.label ?? project.name}>
      <span className="block truncate text-sm text-sidebar-foreground/90">{project.name}</span>
      {project.context ? (
        <span className="block truncate text-2xs leading-3 text-sidebar-muted-foreground">{project.context}</span>
      ) : null}
    </span>
  );
}

function defaultThread(thread: AttentionThread) {
  return <span className="truncate text-xs text-sidebar-muted-foreground">{thread.title}</span>;
}

function moveStoredProject(projectKey: string, folderId: string | null) {
  if (folderId == null) removeProjectFromFolderAndSave(projectKey);
  else moveProjectToFolderAndSave(projectKey, folderId);
}

/** Folders and unfiled projects. A closed folder still shows needing thread titles. */
export function FolderTree<P extends FolderTreeProject, T extends AttentionThread>(
  props: FolderTreeProps<P, T>,
) {
  const stored = useSyncExternalStore(subscribeFolders, getFolders, getFolders);
  const folders = props.folders ?? stored;
  const undoLabel = props.folders ? undefined : folderUndoLabel(stored);
  const [later] = useLocalStorage(laterKey, emptyLater, laterSchema);
  const snoozed = useMemo(() => {
    const filed = new Set(folders.flatMap((folder) => folder.projectKeys));
    if (!filed.size) return [];
    const visible = new Set(props.projects.map((project) => project.key).filter((key) => filed.has(key)));
    return props.threads.filter(
      (thread) =>
        thread.snoozedUntil &&
        thread.archivedAt == null &&
        thread.deletedAt == null &&
        visible.has(threadProjectKey(thread)),
    );
  }, [folders, props.projects, props.threads]);
  const wake = useSnoozeWakeClock(snoozed);
  const layout = useMemo(
    () =>
      layoutFolderTree(folders, props.projects, props.threads, {
        later,
        now: new Date(Math.max(wake, Date.now())).toISOString(),
      }),
    [folders, props.projects, props.threads, later, wake],
  );
  const [draft, setDraft] = useState("");
  const searchButton = useRef<HTMLButtonElement>(null);
  const [search, setSearch] = useState<string | null>(null);
  const searchOpen = search !== null;
  const query = search?.trim().toLowerCase() ?? "";
  const filtering = query.length > 0;
  const names = useMemo(() => {
    if (!searchOpen) return null;
    return {
      folders: new Map(folders.map((folder) => [folder.id, folder.name.toLowerCase()])),
      projects: new Map(props.projects.map((project) => [project.key, project.search ?? project.name.toLowerCase()])),
    };
  }, [searchOpen, folders, props.projects]);
  const rows = useMemo(() => {
    if (!names || !query) return layout;
    const matches = (project: P) => names.projects.get(project.key)?.includes(query);
    const results: typeof layout = [];
    for (const row of layout) {
      if (row.kind === "unfiled") {
        if (matches(row.project)) results.push(row);
      } else if (names.folders.get(row.folder.id)?.includes(query)) {
        results.push(row);
      } else {
        const projects = row.projects.filter(matches);
        if (projects.length) results.push({ ...row, projects });
      }
    }
    return results;
  }, [layout, names, query]);
  const { options, projectKeys, scopedCount, collapsedCount } = useMemo(() => {
    const projectKeys = new Set(props.projects.map((project) => project.key));
    let scopedCount = 0;
    let collapsedCount = 0;
    // Keep every folder available for moves and management in saved order.
    const options = folders.map((folder) => {
      if (folderInScope(folder, projectKeys)) {
        scopedCount++;
        if (folder.collapsed) collapsedCount++;
      }
      return (
        <option key={folder.id} value={folder.id}>
          {folder.name}
        </option>
      );
    });
    return { options, projectKeys, scopedCount, collapsedCount };
  }, [folders, props.projects]);
  const reorder =
    !filtering && folders.length > 1
      ? props.onMoveFolder ?? (props.folders ? undefined : moveFolderAndSave)
      : undefined;
  const setAll =
    props.onSetAllFoldersCollapsed ??
    (props.folders || props.onToggleFolder ? undefined : setAllFoldersCollapsedAndSave);
  const rename = props.onRenameFolder ?? (props.folders ? undefined : renameFolderAndSave);
  const remove = props.onDeleteFolder ?? (props.folders ? undefined : deleteFolderAndSave);
  const toggle = props.onToggleFolder ?? (props.folders ? undefined : toggleFolderCollapsedAndSave);
  const create = props.onCreateFolder ?? (props.folders ? undefined : createFolderAndSave);
  const move = props.onMoveProject ?? (props.folders ? undefined : moveStoredProject);

  return (
    <div className={cn("flex flex-col gap-0.5", props.className)} data-testid="hyperlattice-folder-tree">
      <form
        className="flex items-center gap-1 px-1 pb-1"
        onSubmit={(event) => {
          event.preventDefault();
          if (!create || !draft.trim()) return;
          create(draft.trim());
          setDraft("");
        }}
      >
        <input
          value={draft}
          disabled={!create}
          onChange={(event) => setDraft(event.target.value)}
          placeholder="New folder"
          aria-label="New folder"
          className="h-7 min-w-0 flex-1 rounded-md bg-transparent px-2 text-xs outline-none ring-1 ring-sidebar-border focus-visible:ring-ring"
        />
        <button
          type="submit"
          disabled={!create || !draft.trim()}
          aria-label="Create folder"
          className="inline-flex size-7 items-center justify-center rounded-md text-sidebar-muted-foreground hover:bg-sidebar-row-hover disabled:opacity-40"
        >
          <PlusIcon aria-hidden className="size-3.5" />
        </button>
        <Button
          ref={searchButton}
          type="button"
          variant="ghost"
          size="compact"
          aria-label={searchOpen ? "Close folder search" : "Search folders and projects"}
          aria-expanded={searchOpen}
          onClick={() => setSearch(searchOpen ? null : "")}
        >
          {searchOpen ? (
            <XIcon aria-hidden className="size-3.5" />
          ) : (
            <SearchIcon aria-hidden className="size-3.5" />
          )}
        </Button>
        {!filtering && scopedCount > 1 && setAll ? (
          <>
            <Button
              type="button"
              variant="ghost"
              size="compact"
              aria-label="Expand folders with projects in this view, including shared folders"
              title="Expand folders with projects in this view, including shared folders"
              disabled={collapsedCount === 0}
              onClick={() => setAll(false, projectKeys)}
            >
              <ChevronsUpDownIcon aria-hidden className="size-3.5" />
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="compact"
              aria-label="Collapse folders with projects in this view, including shared folders"
              title="Collapse folders with projects in this view, including shared folders"
              disabled={collapsedCount === scopedCount}
              onClick={() => setAll(true, projectKeys)}
            >
              <ChevronsDownUpIcon aria-hidden className="size-3.5" />
            </Button>
          </>
        ) : null}
      </form>
      {searchOpen ? (
        <div className="px-1 pb-1">
          <Input
            autoFocus
            type="search"
            size="compact"
            aria-label="Search folders and projects"
            placeholder="Search folders and projects"
            value={search}
            onChange={(event) => setSearch(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key !== "Escape" || event.nativeEvent.isComposing) return;
              event.preventDefault();
              event.stopPropagation();
              setSearch(null);
              searchButton.current?.focus();
            }}
          />
          {filtering && !rows.length ? (
            <p role="status" className="px-2 pt-1 text-xs text-sidebar-muted-foreground">
              No matching folders or projects
            </p>
          ) : null}
        </div>
      ) : null}
      {undoLabel ? (
        <div className="flex items-center justify-between px-2 text-xs text-sidebar-muted-foreground">
          <span role="status">{undoLabel}</span>
          <Button type="button" size="compact" variant="ghost" onClick={() => undoFolderChange(stored)}>
            Undo
          </Button>
        </div>
      ) : null}
      <ul className="flex flex-col">
        {rows.map((row, index) =>
          row.kind === "unfiled" ? (
            <li key={`project:${row.project.key}`} className="list-none">
              <ProjectRow
                project={row.project}
                options={options}
                currentFolderId={null}
                onMove={move}
                {...(props.renderProject ? { renderProject: props.renderProject } : {})}
              />
            </li>
          ) : (
            <li key={`folder:${row.folder.id}`} className="list-none" data-folder-id={row.folder.id}>
              <div className="flex items-center">
                <button
                  type="button"
                  aria-expanded={filtering || !row.folder.collapsed}
                  disabled={filtering || !toggle}
                  onClick={() => toggle?.(row.folder.id)}
                  className="flex h-8 min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-(--control-radius) px-2 text-left outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                >
                  <FolderIcon aria-hidden className="size-3.5 shrink-0 text-sidebar-muted-foreground" />
                  <span className="min-w-0 flex-1 truncate text-sm font-medium text-sidebar-foreground/90">
                    {row.folder.name}
                  </span>
                  <span className="text-xs text-sidebar-muted-foreground tabular-nums">
                    {row.projects.length}
                    <span className="sr-only"> visible projects</span>
                  </span>
                  {row.needsAttention ? (
                    <span
                      data-testid="folder-needs-you"
                      className="size-1.5 shrink-0 rounded-full bg-warning"
                      title="Needs you"
                    >
                      <span className="sr-only">Needs you</span>
                    </span>
                  ) : null}
                  <ChevronDownIcon
                    aria-hidden
                    className={cn(
                      "size-3 shrink-0 text-sidebar-muted-foreground transition-transform",
                      !filtering && row.folder.collapsed && "-rotate-90",
                    )}
                  />
                </button>
                {rename || (remove && (!filtering || !row.folder.projectKeys.length)) || reorder ? (
                  <FolderActions
                    folder={row.folder}
                    rename={rename}
                    remove={filtering && row.folder.projectKeys.length ? undefined : remove}
                    reorder={reorder}
                    first={index === 0}
                    last={index === folders.length - 1}
                  />
                ) : null}
              </div>
              {!filtering && row.folder.collapsed ? (
                row.needsAttention ? (
                  <ul className="mb-1 ml-4 flex flex-col" data-testid="folder-needing-threads">
                    {row.needing.map((thread) => (
                      <li
                        key={`${thread.environmentId}/${thread.id}`}
                        className="list-none truncate px-2 py-0.5"
                      >
                        {props.renderThread ? props.renderThread(thread) : defaultThread(thread)}
                      </li>
                    ))}
                  </ul>
                ) : null
              ) : (
                <ul className="mb-1 ml-3 flex flex-col border-l border-sidebar-border pl-1">
                  {row.projects.map((project) => (
                    <li key={`project:${project.key}`} className="list-none">
                      <ProjectRow
                        project={project}
                        options={options}
                        currentFolderId={row.folder.id}
                        onMove={move}
                        {...(props.renderProject ? { renderProject: props.renderProject } : {})}
                      />
                      {props.showExpandedThreads !== false ? (
                        <ul className="ml-3 flex flex-col">
                          {row.threadsByProject.get(project.key)?.map((thread) => (
                            <li
                              key={`${thread.environmentId}/${thread.id}`}
                              className="list-none truncate px-2 py-0.5"
                            >
                              {props.renderThread ? props.renderThread(thread) : defaultThread(thread)}
                            </li>
                          ))}
                        </ul>
                      ) : null}
                    </li>
                  ))}
                </ul>
              )}
            </li>
          ),
        )}
      </ul>
    </div>
  );
}

function ProjectRow<P extends FolderTreeProject>({
  project,
  options,
  currentFolderId,
  onMove,
  renderProject,
}: {
  project: P;
  options: readonly ReactNode[];
  currentFolderId: string | null;
  onMove: ((projectKey: string, folderId: string | null) => void) | undefined;
  renderProject?: (project: P) => ReactNode;
}) {
  return (
    <div className="flex h-8 items-center gap-1 px-2">
      <div className="min-w-0 flex-1 truncate">{renderProject ? renderProject(project) : defaultProject(project)}</div>
      {options.length > 0 && onMove ? (
        <select
          aria-label={`Folder for ${project.label ?? project.name}`}
          className="max-w-24 truncate bg-transparent text-2xs text-sidebar-muted-foreground focus-visible:ring-2 focus-visible:ring-ring"
          value={currentFolderId ?? ""}
          onChange={(event) => onMove(project.key, event.target.value === "" ? null : event.target.value)}
        >
          <option value="">Unfiled</option>
          {options}
        </select>
      ) : null}
    </div>
  );
}

function FolderActions({
  folder,
  reorder,
  first,
  last,
  rename,
  remove,
}: {
  folder: Folder;
  reorder: ((id: string, offset: -1 | 1) => void) | undefined;
  first: boolean;
  last: boolean;
  rename: ((id: string, name: string) => void) | undefined;
  remove: ((id: string) => void) | undefined;
}) {
  const [open, setOpen] = useState(false);
  const [name, setName] = useState(folder.name);
  const [confirm, setConfirm] = useState(false);
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        if (next) {
          setName(folder.name);
          setConfirm(false);
        }
        setOpen(next);
      }}
    >
      <PopoverTrigger
        aria-label={`Manage folder ${folder.name}`}
        className="grid size-7 place-items-center rounded-md hover:bg-sidebar-row-hover"
      >
        <EllipsisIcon aria-hidden className="size-4" />
      </PopoverTrigger>
      <PopoverPopup align="end" width="sm" padding="compact" aria-label={`Manage ${folder.name}`}>
        {rename && !confirm ? (
          <form
            className="flex items-center gap-1"
            onSubmit={(event) => {
              event.preventDefault();
              if (!name.trim()) return;
              rename(folder.id, name.trim());
              setOpen(false);
            }}
          >
            <Input
              size="compact"
              aria-label="Folder name"
              value={name}
              onChange={(event) => setName(event.currentTarget.value)}
            />
            <Button type="submit" size="compact" disabled={!name.trim() || name.trim() === folder.name}>
              Rename
            </Button>
          </form>
        ) : null}
        {reorder && !confirm ? (
          <div className="mt-1 flex gap-1">
            {([-1, 1] as const).map((offset) => (
              <Button
                key={offset}
                size="compact"
                variant="ghost"
                disabled={offset === -1 ? first : last}
                onClick={() => {
                  reorder(folder.id, offset);
                  setOpen(false);
                }}
              >
                {offset === -1 ? "Move up" : "Move down"}
              </Button>
            ))}
          </div>
        ) : null}
        {confirm ? (
          <p role="status" className="break-words text-xs">
            Delete {folder.name}? All projects in this folder will become unfiled.
          </p>
        ) : null}
        {remove ? (
          <div className="mt-1 flex justify-end gap-1">
            {confirm ? (
              <Button size="compact" variant="ghost" onClick={() => setConfirm(false)}>
                Cancel
              </Button>
            ) : null}
            <Button
              size="compact"
              variant="ghost"
              className="text-destructive"
              onClick={() => {
                if (!confirm) setConfirm(true);
                else {
                  setOpen(false);
                  remove(folder.id);
                }
              }}
            >
              {confirm ? "Confirm deletion" : "Delete folder"}
            </Button>
          </div>
        ) : null}
      </PopoverPopup>
    </Popover>
  );
}
