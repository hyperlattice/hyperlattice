import type {
  EnvironmentId,
  PoolMine,
  PoolOffer,
  PoolOfferInput,
  PoolSkill,
  PoolSkillSummary,
} from "@t3tools/contracts";
import { diffLines } from "diff";
import { ArrowLeftIcon, RefreshCwIcon } from "lucide-react";
import { memo, useEffect, useState } from "react";

import { Button } from "../components/ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../components/ui/dialog";
import { Input } from "../components/ui/input";
import { useCustomThemes } from "../hooks/useCustomThemes";
import { cn } from "../lib/utils";
import { usePrimaryEnvironmentId } from "../state/environments";
import { installCustomTheme } from "../themePalette";
import { describe, useAction } from "./links";
import type { Person } from "./people-state";
import { colorsOnly, compareFiles, pool, readColors } from "./pool";

interface Source {
  id: EnvironmentId;
  label: string;
  online: boolean;
}
interface Review {
  skill: PoolSkill;
  previous: PoolSkill | null;
  files: ReturnType<typeof compareFiles>;
}

export function PoolDialog({ people, close }: { people: Person[]; close: () => void }) {
  const local = usePrimaryEnvironmentId();
  const sources: Source[] = people.flatMap((person) =>
    person.devices.flatMap((device) =>
      device.link && device.link.gets !== "none" && device.environment
        ? [
            {
              id: device.environment,
              label: `${person.name} · ${device.name}`,
              online: device.online,
            },
          ]
        : [],
    ),
  );
  const [selected, setSelected] = useState<EnvironmentId | null>(null);
  const source = sources.find(({ id }) => id === selected);
  const [version, refresh] = useState(0);
  const [notice, announce] = useState("");
  const [query, search] = useState("");
  const [locked, lock] = useState(false);
  const reload = (message = "") => {
    announce(message);
    refresh((previous) => previous + 1);
  };
  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogPopup className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>Shared skills and themes</DialogTitle>
          <DialogDescription>
            {source
              ? "Add a local copy. Later changes need your review."
              : "Choose what linked people can copy. Skills stay private until you share a reviewed version."}
          </DialogDescription>
          <div className="mt-1 flex items-center gap-2">
            <select
              className="h-8 min-w-0 flex-1 rounded-lg border border-input bg-background px-2 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
              aria-label="Browse a device"
              value={source?.id ?? ""}
              disabled={locked}
              onChange={(event) => {
                setSelected(sources.find(({ id }) => id === event.target.value)?.id ?? null);
                search("");
                reload();
              }}
            >
              <option value="">This device</option>
              {sources.map(({ id, label, online }) => (
                <option key={id} value={id} disabled={!online}>
                  {label}
                  {online ? "" : " (offline)"}
                </option>
              ))}
            </select>
            <Button
              variant="outline"
              size="icon-sm"
              aria-label="Refresh pool"
              disabled={locked}
              onClick={() => reload()}
            >
              <RefreshCwIcon />
            </Button>
          </div>
          {notice && (
            <p role="status" className="text-sm text-success">
              {notice}
            </p>
          )}
        </DialogHeader>
        {local ? (
          <Library
            key={JSON.stringify([local, source?.id, version])}
            local={local}
            source={source}
            reload={reload}
            query={query}
            search={search}
            lock={lock}
          />
        ) : (
          <DialogPanel>Waiting for this device…</DialogPanel>
        )}
      </DialogPopup>
    </Dialog>
  );
}

function Library({
  local,
  source,
  query,
  search,
  reload,
  lock,
}: {
  local: EnvironmentId;
  source: Source | undefined;
  query: string;
  search: (value: string) => void;
  reload: (message: string) => void;
  lock: (busy: boolean) => void;
}) {
  const custom = useCustomThemes();
  const [data, setData] = useState<{ mine: PoolMine; remote: PoolOffer | null } | null>(null);
  const [error, setError] = useState("");
  const [review, setReview] = useState<Review | null>(null);
  const { busy, problem, run } = useAction();
  const remoteId = source?.id;
  useEffect(() => {
    const abort = new AbortController();
    Promise.all([
      pool.mine(local, abort.signal),
      remoteId ? pool.offered(remoteId, abort.signal) : null,
    ])
      .then(([mine, remote]) => {
        if (!abort.signal.aborted) setData({ mine, remote });
      })
      .catch((cause) => {
        if (!abort.signal.aborted) setError(describe(cause));
      });
    return () => abort.abort();
  }, [local, remoteId]);
  useEffect(() => {
    lock(busy);
    return () => lock(false);
  }, [busy, lock]);
  if (!data)
    return (
      <DialogPanel>
        {error ? <p role="alert">{error}</p> : "Reading skills and themes…"}
      </DialogPanel>
    );

  const { mine, remote } = data;
  const pins = mine.skills
    .filter((skill) => skill.offered)
    .map(({ name, digest }) => ({ name, digest }));
  const publish = async (input: PoolOfferInput, message: string) => {
    await pool.offer(local, input);
    reload(message);
  };
  const preview = (summary: PoolSkillSummary, prior?: PoolSkillSummary) =>
    void run(async () => {
      const [skill, previous] = await Promise.all([
        pool.skill(remoteId ?? local, summary),
        prior ? pool.skill(local, prior) : null,
      ]);
      setReview({ skill, previous, files: compareFiles(skill, previous) });
    });

  if (review) {
    const { skill, previous, files } = review;
    const accept = () =>
      void run(async () => {
        if (source) {
          await pool.add(local, {
            skill,
            from: source.label.slice(0, 200),
            replaces: previous?.digest ?? null,
          });
          reload(`${skill.name} ${previous ? "updated" : "added"} on this device.`);
        } else {
          await publish(
            { skills: [...pins, { name: skill.name, digest: skill.digest }], themes: mine.themes },
            `Shared this version of ${skill.name}.`,
          );
        }
      });
    return (
      <>
        <DialogPanel key="review">
          <div className="flex items-center gap-2">
            <Button
              size="icon-sm"
              variant="ghost"
              disabled={busy}
              aria-label="Back to pool"
              onClick={() => setReview(null)}
            >
              <ArrowLeftIcon />
            </Button>
            <h3 className="min-w-0 flex-1 truncate font-semibold">{skill.name}</h3>
            <span className="text-xs text-muted-foreground">
              {skill.files.length} {skill.files.length === 1 ? "file" : "files"}
            </span>
          </div>
          <p className="text-sm text-muted-foreground">
            {source
              ? "Review every file. Agents can run scripts and follow instructions from this skill."
              : "Everyone linked to this device with access can copy these files. Check for secrets the scanner may have missed. Edits stop sharing until you review again."}
          </p>
          {files.map((file) => (
            <FilePreview key={file.path} file={file} />
          ))}
        </DialogPanel>
        <DialogFooter>
          {problem && (
            <p className="w-full text-sm text-destructive-foreground" role="alert">
              {problem}
            </p>
          )}
          <Button variant="outline" disabled={busy} onClick={() => setReview(null)}>
            Cancel
          </Button>
          <Button disabled={busy} onClick={accept}>
            {source ? (previous ? "Replace local copy" : "Add skill") : "Share this version"}
          </Button>
        </DialogFooter>
      </>
    );
  }

  const term = query.toLowerCase().trim();
  const installedSkills = new Map(mine.skills.map((skill) => [skill.name.toLowerCase(), skill]));
  const sharedThemes = new Set(mine.themes.map((theme) => theme.id));
  const installedThemes = new Set(custom.map((theme) => theme.id));
  const skills = (remote ?? mine).skills.filter((skill) =>
    `${skill.name} ${skill.description}`.toLowerCase().includes(term),
  );
  const themes = remote?.themes ?? [
    ...mine.themes,
    ...custom.filter((theme) => !sharedThemes.has(theme.id)).map(colorsOnly),
  ];
  const shown = themes.filter((theme) => theme.name.toLowerCase().includes(term));
  return (
    <DialogPanel key="list">
      <Input
        type="search"
        aria-label="Find a skill or theme"
        placeholder="Find a skill or theme"
        value={query}
        onChange={(e) => search(e.currentTarget.value)}
      />
      {problem && (
        <p className="text-sm text-destructive-foreground" role="alert">
          {problem}
        </p>
      )}
      <section>
        <h3 className="font-semibold text-sm">Themes</h3>
        <p className="mt-0.5 text-xs text-muted-foreground">
          Only colors are shared. Manage themes in Settings → Appearance.
        </p>
        {shown.length === 0 && (
          <Empty>
            {term ? "No matches" : source ? "No shared themes" : "No custom themes yet"}
          </Empty>
        )}
        {shown.map((theme) => {
          const shared = sharedThemes.has(theme.id);
          const installed = installedThemes.has(theme.id);
          const colors = readColors(theme);
          const change = () =>
            void run(async () => {
              if (source) {
                if (colors) installCustomTheme(colors);
                reload(`Added ${theme.name} to Appearance.`);
              } else {
                await publish(
                  {
                    skills: pins,
                    themes: shared
                      ? mine.themes.filter((entry) => entry.id !== theme.id)
                      : [...mine.themes, theme],
                  },
                  shared ? "Stopped sharing this theme." : "Shared this palette.",
                );
              }
            });
          return (
            <div className="flex items-center gap-3 py-2" key={theme.id}>
              <Palette parsed={colors} />
              <span className="min-w-0 flex-1 truncate text-sm">{theme.name}</span>
              <Button
                variant="outline"
                size="compact"
                disabled={busy || !colors || (!!source && installed)}
                onClick={change}
              >
                {!colors
                  ? "Invalid theme"
                  : source
                    ? installed
                      ? "Installed"
                      : "Add theme"
                    : shared
                      ? "Unshare"
                      : "Share colors"}
              </Button>
            </div>
          );
        })}
      </section>
      <section>
        <h3 className="mb-1 font-semibold text-sm">Skills</h3>
        {skills.length === 0 && (
          <Empty>
            {term ? "No matches" : source ? "No shared skills" : "No personal skills found"}
          </Empty>
        )}
        <ul className="divide-y divide-border/60">
          {skills.map((skill) => {
            const current = installedSkills.get(skill.name.toLowerCase());
            const shared = !source && current?.offered;
            const identical = source && current?.digest === skill.digest;
            const conflict =
              source &&
              current &&
              !identical &&
              (!current.added ||
                current.added.digest !== current.digest ||
                current.name !== skill.name);
            const issue =
              current?.problem || (conflict && "A personal or edited copy already exists.");
            return (
              <li className="flex items-center gap-3 py-2.5" key={skill.name}>
                <div className="min-w-0 flex-1">
                  <div className="truncate text-sm font-medium">{skill.name}</div>
                  <p className="line-clamp-2 text-xs text-muted-foreground">
                    {issue || skill.description || `${skill.files} files`}
                  </p>
                  {current?.added && (
                    <p className="truncate text-xs text-muted-foreground">
                      Local copy from {current.added.from}
                    </p>
                  )}
                </div>
                <Button
                  size="compact"
                  variant={shared ? "secondary" : "outline"}
                  disabled={busy || !!issue || !!identical}
                  onClick={() =>
                    shared
                      ? void run(() =>
                          publish(
                            {
                              skills: pins.filter((pin) => pin.name !== skill.name),
                              themes: mine.themes,
                            },
                            `Stopped sharing ${skill.name}.`,
                          ),
                        )
                      : preview(skill, source ? current : undefined)
                  }
                >
                  {issue
                    ? "Unavailable"
                    : shared
                      ? "Unshare"
                      : identical
                        ? "Installed"
                        : !source
                          ? "Review & share"
                          : current
                            ? "Review update"
                            : "Review & add"}
                </Button>
              </li>
            );
          })}
        </ul>
      </section>
    </DialogPanel>
  );
}

function Empty({ children }: { children: string }) {
  return <p className="py-3 text-sm text-muted-foreground">{children}</p>;
}

function Palette({ parsed }: { parsed: ReturnType<typeof readColors> }) {
  if (!parsed) return null;
  const { canvas, chrome, text, accent } = parsed.colors;
  return (
    <div className="flex overflow-hidden rounded-md border" aria-hidden>
      {[canvas, chrome, text, accent].map((backgroundColor, index) => (
        <span key={index} className="h-6 w-4" style={{ backgroundColor }} />
      ))}
    </div>
  );
}

const FilePreview = memo(function FilePreview({ file }: { file: Review["files"][number] }) {
  const changes =
    file.change === "Changed"
      ? diffLines(file.before!, file.after!, { maxEditLength: 500, timeout: 40 })
      : null;
  return (
    <section className="overflow-hidden rounded-lg border">
      <h4 className="flex justify-between gap-2 bg-muted px-3 py-2 text-xs font-medium">
        <span className="break-all">{file.path}</span>
        {file.change}
      </h4>
      <pre
        dir="ltr"
        className="overflow-x-auto whitespace-pre-wrap p-3 font-mono text-xs [overflow-wrap:anywhere]"
      >
        {changes ? (
          changes.map((line, i) => (
            <span
              key={i}
              className={cn(
                line.added && "bg-success/15",
                line.removed && "bg-destructive/15 line-through",
              )}
            >
              {line.value}
            </span>
          ))
        ) : changes === undefined ? (
          <>
            <del>{file.before}</del>
            {"\n"}
            <ins>{file.after}</ins>
          </>
        ) : (
          (file.after ?? file.before)
        )}
      </pre>
    </section>
  );
});
