import { useAtomValue } from "@effect/atom-react";
import type { ScopedThreadRef } from "@t3tools/contracts";
import { CheckIcon } from "lucide-react";
import { useRef, useState, useSyncExternalStore } from "react";

import { DialogWindow } from "../../../components/DialogWindow";
import { Button } from "../../../components/ui/button";
import {
  Command,
  CommandGroup,
  CommandGroupLabel,
  CommandInput,
  CommandItem,
  CommandList,
} from "../../../components/ui/command";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogPopup,
  DialogTitle,
} from "../../../components/ui/dialog";
import { iconPickerDialog } from "./iconMenu";
import { threadIconComponent, useThreadIcon } from "./ThreadIcon";
import {
  clearThreadIcon,
  getRecentIcons,
  keyForThread,
  setThreadIcon,
  subscribeRecentIcons,
  THREAD_ICON_PALETTE,
} from "./threadIcons";

const choices = new Map(THREAD_ICON_PALETTE.map((item) => [item.id, item] as const));

/** Pick or clear the icon of one thread. */
export function IconPicker({
  threadRef,
  close,
}: {
  threadRef: ScopedThreadRef;
  close: () => void;
}) {
  const key = keyForThread(threadRef.environmentId, threadRef.threadId);
  const chosen = useThreadIcon(key);
  const recent = useSyncExternalStore(subscribeRecentIcons, getRecentIcons, getRecentIcons);
  const input = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const search = query.trim().toLowerCase().replaceAll("-", " ");
  const showRecent = !search && recent.length > 0;
  const matches = THREAD_ICON_PALETTE.filter(({ id, label }) =>
    showRecent
      ? !recent.includes(id)
      : label.toLowerCase().includes(search) || id.replaceAll("-", " ").includes(search),
  );

  function option({ id, label }: (typeof THREAD_ICON_PALETTE)[number]) {
    const Icon = threadIconComponent(id);
    return (
      <CommandItem
        key={id}
        value={id}
        aria-current={chosen === id || undefined}
        onClick={() => {
          setThreadIcon(key, id);
          close();
        }}
      >
        <Icon aria-hidden className="size-4" />
        {label}
        {chosen === id && <CheckIcon aria-hidden className="ms-auto size-4" />}
      </CommandItem>
    );
  }

  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogPopup className="max-w-xs" initialFocus={input} showCloseButton={false}>
        <DialogTitle className="sr-only">Choose a thread icon</DialogTitle>
        <DialogDescription className="sr-only">
          Choose an icon to show while this thread is pinned.
        </DialogDescription>
        <Command mode="none" value={query} onValueChange={setQuery} aria-label="Thread icons">
          <CommandInput
            ref={input}
            placeholder="Search icons..."
            aria-label="Search icons"
            showClear
          />
          <CommandList className="max-h-64 overflow-y-auto border-t">
            {showRecent && (
              <CommandGroup>
                <CommandGroupLabel>Recent</CommandGroupLabel>
                {recent.map((id) => option(choices.get(id)!))}
              </CommandGroup>
            )}
            {matches.length > 0 && (
              <CommandGroup>
                {showRecent && <CommandGroupLabel>Other icons</CommandGroupLabel>}
                {matches.map(option)}
              </CommandGroup>
            )}
          </CommandList>
          {matches.length === 0 && !showRecent && (
            <div className="flex flex-col items-center gap-2 py-5 text-sm text-muted-foreground">
              <span role="status">No icons found. Try “star” or “plant”.</span>
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  setQuery("");
                  input.current?.focus();
                }}
              >
                Show all icons
              </Button>
            </div>
          )}
        </Command>
        <DialogFooter className="flex-row justify-end px-3 py-2">
          <Button
            variant="outline"
            size="sm"
            disabled={chosen === null}
            onClick={() => {
              clearThreadIcon(key);
              close();
            }}
          >
            Reset icon
          </Button>
          <Button variant="outline" size="sm" onClick={close}>
            Cancel
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}

/** Mount it once. */
export function IconPickerHost() {
  const request = useAtomValue(iconPickerDialog.atom);
  if (request === null) return null;
  const close = () => iconPickerDialog.close(request);
  return (
    <DialogWindow key={request.id} onWindowClosed={close}>
      <IconPicker threadRef={request.threadRef} close={close} />
    </DialogWindow>
  );
}
