import type { ScopedThreadRef } from "@t3tools/contracts";
import { FolderDownIcon, LoaderCircleIcon } from "lucide-react";
import { type ReactNode, use } from "react";

import {
  ReadOnlyComposerBar,
  ReadOnlyComposerLead,
  ReadOnlyComposerStatus,
} from "../../components/chat/ReadOnlyComposerBar";
import { Button } from "../../components/ui/button";
import { Toggle, ToggleGroup } from "../../components/ui/toggle-group";
import { cn } from "../../lib/utils";
import { Suggest } from "../handoff/Suggest";
import { hueOf } from "../Initial";
import { Avatar } from "../people/Avatar";
import { noneShared, usageOf } from "./sources";
import { type AiSources, AiSourcesContext } from "./useAiSources";

/** Whose usage a closed model picker draws on. Empty while it is yours. */
export const lenderLabel = (sources: AiSources | null) =>
  sources?.lender ? usageOf(sources.lender.name ?? "Someone else") : null;

/** The person's face on a closed model picker. Its label says the same in words. */
export function LenderTile() {
  const lender = use(AiSourcesContext)?.lender;
  if (!lender) return null;
  return (
    <Avatar
      person={lender.id}
      name={lender.name ?? "?"}
      className="mx-0! size-4.5! shrink-0 rounded-[5px] ring-1 ring-foreground/10"
    />
  );
}

/** Says whose AI the models below are, and changes it. Nothing if only yours is involved. */
export function SourceTabs({ onLeave }: { onLeave: () => void }) {
  const sources = use(AiSourcesContext);
  if (!sources) return null;
  const { choices, lender, missing, watching, moving, locked, clone } = sources;
  return (
    <div
      className={cn(
        "flex shrink-0 flex-col border-b border-border/70",
        // As wide as with models: an open popup that grows sideways leaves the window.
        watching && "sm:w-138",
      )}
      data-ai-sources
    >
      {choices.length > 0 ? (
        <ToggleGroup
          aria-label="Whose AI to use"
          aria-busy={moving}
          variant="default"
          className="w-full gap-1 overflow-x-auto p-1.5"
          value={choices.flatMap(({ key, selected }) => (selected ? [key] : []))}
          onValueChange={([key]) => {
            const environment = choices.find((choice) => choice.key === key)?.environment;
            if (environment && !moving) sources.choose(environment);
          }}
        >
          {choices.map((choice) => {
            const disabled = choice.environment === null || (locked !== null && !choice.selected);
            return (
              <Toggle
                key={choice.key}
                value={choice.key}
                aria-label={`${choice.label}. ${choice.detail}`}
                disabled={disabled}
                className="h-auto min-w-36 flex-1 basis-0 justify-start gap-2 px-2 py-1.5 text-start sm:h-auto"
                style={choice.key === "you" ? undefined : tint(choice.name, choice.selected)}
              >
                <Avatar
                  person={choice.key}
                  name={choice.name}
                  className="mx-0! size-6! shrink-0 rounded-md opacity-100!"
                  asleep={disabled}
                />
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="truncate text-sm leading-5 font-medium">{choice.label}</span>
                  <span className="truncate text-xs leading-4 font-normal text-muted-foreground">
                    {choice.detail}
                  </span>
                </span>
              </Toggle>
            );
          })}
        </ToggleGroup>
      ) : lender ? (
        <div className="flex items-center gap-2 px-3 py-2" style={tint(lender.name ?? "?", true)}>
          <Avatar person={lender.id} name={lender.name ?? "?"} className="size-6 shrink-0 rounded-md" />
          <span className="min-w-0 truncate text-sm font-medium">{lenderLabel(sources)}</span>
        </div>
      ) : null}
      {watching && lender?.name ? <Note>{noneShared(lender.name)}</Note> : null}
      {choices.length > 0 && missing ? (
        <Note
          action={
            clone ? (
              <Button
                size="xs"
                variant="outline"
                onClick={() => {
                  onLeave();
                  clone();
                }}
              >
                <FolderDownIcon />
                Add to this device
              </Button>
            ) : null
          }
        >
          {missing.reason}
        </Note>
      ) : null}
      {locked && choices.length > 1 ? <Note>{locked}</Note> : null}
      <span role="status" className="sr-only">
        {moving ? "Changing whose AI is used" : ""}
      </span>
    </div>
  );
}

function Note({ children, action }: { children: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex items-center gap-2 px-3 pt-0.5 pb-2 text-xs text-muted-foreground">
      <span className="min-w-0 flex-1 text-pretty">{children}</span>
      {action}
    </div>
  );
}

const tint = (name: string, strong: boolean) =>
  strong ? { backgroundColor: `oklch(0.72 0.11 ${hueOf(name)} / 0.16)` } : undefined;

/** The models of the source. Hidden while there are none to run, and still while it changes. */
export function SourceModels({
  sources,
  children,
}: {
  sources: AiSources | null;
  children: ReactNode;
}) {
  if (sources?.watching) return null;
  if (!sources) return children;
  return (
    <div className="relative" inert={sources.moving}>
      <div className={cn("motion-safe:transition-opacity", sources.moving && "opacity-40")}>
        {children}
      </div>
      {sources.moving ? (
        <LoaderCircleIcon className="absolute inset-0 m-auto size-5 text-muted-foreground motion-safe:animate-spin" />
      ) : null}
    </div>
  );
}

/** Stands where the composer would, in a thread whose owner lets you run nothing. */
export function WatchingBar({
  sources,
  thread = null,
}: {
  sources: AiSources;
  /** Not for a draft: its owner has no such thread. */
  thread?: ScopedThreadRef | null;
}) {
  const { lender, missing, clone, startOwn } = sources;
  const name = lender?.name ?? "Someone";
  return (
    <ReadOnlyComposerBar
      actions={
        <div className="flex shrink-0 gap-1.5 @max-[560px]/composer-surface:flex-col">
          {thread ? <Suggest key={thread.threadId} thread={thread} /> : null}
          {startOwn ? (
            <Button size="sm" variant="outline" onClick={startOwn}>
              Start your own thread
            </Button>
          ) : clone ? (
            <Button size="sm" variant="outline" onClick={clone}>
              <FolderDownIcon />
              Add project to this device
            </Button>
          ) : null}
        </div>
      }
    >
      <ReadOnlyComposerLead>
        <Avatar person={lender?.id} name={name} className="size-5 shrink-0 rounded-[5px]" />
        <span className="shrink-0 font-medium text-foreground">You're watching</span>
      </ReadOnlyComposerLead>
      <ReadOnlyComposerStatus>
        {noneShared(name)}
        {startOwn || clone || !missing ? null : ` ${missing.reason}`}
      </ReadOnlyComposerStatus>
    </ReadOnlyComposerBar>
  );
}
