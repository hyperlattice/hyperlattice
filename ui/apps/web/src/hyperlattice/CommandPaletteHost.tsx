import { useGT } from "gt-react";
import { lazy, Suspense, useRef, type ReactNode, type RefObject } from "react";

import {
  dispatchCommandPalette,
  getCommandPaletteReturnFocus,
  useCommandPaletteMount,
  useCommandPalettePopupMount,
  useCommandPaletteStore,
} from "../commandPaletteStore";
import { ComposerHandleContext, useComposerHandleContext } from "../composerHandleContext";
import { cn } from "../lib/utils";
import { restoreWorkspaceFocusFromPalette } from "../lib/workspaceFocus";
import type { ChatComposerHandle } from "../components/chat/ChatComposer";
import { ThreadContextDragGhost } from "../components/chat/ThreadContextDragGhost";
import type {
  CommandPaletteOpenIntent,
  CommandPaletteReturnContext,
  SearchOverlayMode,
} from "../components/CommandPalette.logic";
import { CommandDialog, CommandDialogPopup } from "../components/ui/command";

// The portal only mounts its children when opened. Keep shortcuts, focus and drag handling
// in the shell, and load just the requested search surface on first use.
const OpenCommandPaletteDialog = lazy(() => import("../components/CommandPalette"));
const ProjectFilePicker = lazy(() =>
  import("../components/files/ProjectFilePicker").then((m) => ({ default: m.ProjectFilePicker })),
);
const ProjectContentSearchDialog = lazy(() =>
  import("../components/search/ProjectContentSearchDialog").then((m) => ({
    default: m.ProjectContentSearchDialog,
  })),
);

export function CommandPalette({ children }: { children: ReactNode }) {
  useCommandPaletteMount();
  const state = useCommandPaletteStore();
  const setOpen = (open: boolean) => dispatchCommandPalette({ _tag: "SetOpen", open });
  const openChildSearch = (mode: "files" | "content", context: CommandPaletteReturnContext) =>
    dispatchCommandPalette({ _tag: "OpenChildSearch", mode, context });
  const composerHandleRef = useRef<ChatComposerHandle | null>(null);
  const submenuEscapeRef = useRef<(() => boolean) | null>(null);

  return (
    <ComposerHandleContext value={composerHandleRef}>
      <ThreadContextDragGhost />
      <CommandDialog
        open={state.open}
        onOpenChange={(open, eventDetails) => {
          // Held Escape emits repeat keydowns; only a fresh press should step back or close.
          if (!open && eventDetails.reason === "escape-key" && eventDetails.event.repeat) {
            eventDetails.cancel();
            return;
          }
          if (!open && eventDetails.reason === "escape-key" && state.mode !== "command") {
            eventDetails.cancel();
            dispatchCommandPalette({ _tag: "BackToCommand" });
            return;
          }
          if (
            !open &&
            eventDetails.reason === "escape-key" &&
            state.mode === "command" &&
            submenuEscapeRef.current?.()
          ) {
            eventDetails.cancel();
            return;
          }
          setOpen(open);
        }}
      >
        <div className="contents" inert={state.open}>
          {children}
        </div>
        <CommandPaletteDialog
          mode={state.mode}
          session={state.session}
          openIntent={state.openIntent}
          setOpen={setOpen}
          openChildSearch={openChildSearch}
          initialContext={state.restoredSearch}
          submenuEscapeRef={submenuEscapeRef}
        />
      </CommandDialog>
    </ComposerHandleContext>
  );
}

function CommandPalettePopupMountMarker() {
  useCommandPalettePopupMount();
  return null;
}

function CommandPaletteDialog(props: {
  readonly mode: SearchOverlayMode;
  readonly session: number;
  readonly openIntent: CommandPaletteOpenIntent | null;
  readonly setOpen: (open: boolean) => void;
  readonly openChildSearch: (
    mode: "files" | "content",
    context: CommandPaletteReturnContext,
  ) => void;
  readonly initialContext: CommandPaletteReturnContext | undefined;
  readonly submenuEscapeRef: RefObject<(() => boolean) | null>;
}) {
  const gt = useGT();
  const composerHandleRef = useComposerHandleContext();

  return (
    <CommandDialogPopup
      aria-label={
        props.mode === "files"
          ? gt`File picker`
          : props.mode === "content"
            ? gt`Search project contents`
            : gt`Command palette`
      }
      className={cn("overflow-hidden", props.mode === "content" && "h-105")}
      data-command-palette="true"
      data-palette-mode={props.mode}
      data-testid="command-palette"
      finalFocus={() => {
        if (restoreWorkspaceFocusFromPalette()) return false;
        const returnFocus = getCommandPaletteReturnFocus();
        if (returnFocus === false) return false;
        const composer = composerHandleRef?.current;
        // Behind the Settings modal the composer is inert and cannot take focus.
        if (!composer || document.querySelector("[data-app-modal]")) return returnFocus;
        composer.focusAtEnd();
        return false;
      }}
      onBackdropPointerDown={() => {
        props.setOpen(false);
      }}
    >
      <CommandPalettePopupMountMarker />
      <Suspense fallback={<div className="p-4 text-sm text-muted-foreground">{gt`Loading…`}</div>}>
        {props.mode === "files" ? (
          <ProjectFilePicker setOpen={props.setOpen} />
        ) : props.mode === "content" ? (
          <ProjectContentSearchDialog onOpenChange={props.setOpen} />
        ) : (
          <OpenCommandPaletteDialog
            key={props.session}
            openIntent={props.openIntent}
            setOpen={props.setOpen}
            openChildSearch={props.openChildSearch}
            initialContext={props.initialContext}
            submenuEscapeRef={props.submenuEscapeRef}
          />
        )}
      </Suspense>
    </CommandDialogPopup>
  );
}
