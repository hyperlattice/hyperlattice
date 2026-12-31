import { useAtomValue } from "@effect/atom-react";
import { Atom } from "effect/reactivity";
import { ChevronDown } from "lucide-react";
import { memo, useMemo, useSyncExternalStore } from "react";

import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "~/components/ui/popover";
import { appAtomRegistry } from "../../../rpc/atomRegistry";
import { applyToFirstMessage, subscribeInstructions } from "./instructions";

// The same draft can remount or move to another checkout during load balancing.
const skipAtom = Atom.family((_key: string) => Atom.make(false).pipe(Atom.keepAlive));

export function useDraftInstructions(draftKey: string, projectKey: string | null, first: boolean) {
  return useMemo(
    () =>
      first && projectKey
        ? { projectKey, skip: skipAtom(draftKey) }
        : null,
    [first, projectKey, draftKey],
  );
}

export type InstructionPreviewProps = NonNullable<ReturnType<typeof useDraftInstructions>>;

export function snapshotInstructions(preview: InstructionPreviewProps | null) {
  const readSkip = () => !!preview && appAtomRegistry.get(preview.skip);
  const readPrefix = () => (preview ? applyToFirstMessage(preview.projectKey, "", true) : "");
  const skipped = readSkip();
  const prefix = skipped ? "" : readPrefix();
  return {
    prefix,
    changed: () => readSkip() !== skipped || (!skipped && readPrefix() !== prefix),
    clear: () => {
      if (preview && skipped) appAtomRegistry.set(preview.skip, false);
    },
    restore: () => {
      if (preview && skipped) appAtomRegistry.set(preview.skip, true);
    },
  };
}

export const InstructionsPreview = memo(function InstructionsPreview({
  projectKey,
  skip,
}: InstructionPreviewProps) {
  const skipped = useAtomValue(skip);
  const prefix = useSyncExternalStore(
    subscribeInstructions,
    () => applyToFirstMessage(projectKey, "", true),
    () => "",
  );
  if (!prefix) return null;

  return (
    <Popover>
      <PopoverTrigger
        type="button"
        className="mb-1.5 inline-flex items-center gap-1 rounded-md bg-muted px-2 py-1 text-xs text-muted-foreground hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
        aria-label={
          skipped
            ? "Review skipped project instructions"
            : "Review project instructions included with this first message"
        }
      >
        {skipped ? "Project instructions skipped" : "Project instructions"}
        <ChevronDown aria-hidden="true" className="size-3" />
      </PopoverTrigger>
      <PopoverPopup side="top" align="start" width="lg" padding="compact">
        <PopoverTitle className="mb-2 text-xs">
          {skipped ? "Skipped for this first message" : "Prepended to your first message"}
        </PopoverTitle>
        {!skipped && (
          <pre
            role="region"
            tabIndex={0}
            aria-label="Project instructions"
            className="max-h-[40dvh] overflow-auto whitespace-pre-wrap text-xs select-text [overflow-wrap:anywhere]"
          >
            {prefix}
          </pre>
        )}
        <button
          type="button"
          className="mt-2 rounded px-2 py-1 text-xs hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring"
          onClick={() => appAtomRegistry.set(skip, !skipped)}
        >
          {skipped ? "Restore project instructions" : "Skip for this first message"}
        </button>
      </PopoverPopup>
    </Popover>
  );
});
