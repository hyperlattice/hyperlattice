import type { ContextMenuItem, ScopedThreadRef } from "@t3tools/contracts";

import { createThreadDialog } from "../../../components/chat/threadOverlayRetention";
import { readThreadShell } from "../../../state/entities";
import { getThreadIcon, keyForThread } from "./threadIcons";

const CHANGE_ICON = "thread-change-icon";

export const iconPickerDialog = createThreadDialog("hyperlattice:thread-icon");

/** Change the icon of a pinned thread. Nothing while the thread is unpinned or missing. */
export function iconMenu<T extends string>(ref: ScopedThreadRef): ContextMenuItem<T>[] {
  const thread = readThreadShell(ref);
  if (!thread || thread.pinnedAt == null) return [];
  const icon = getThreadIcon(keyForThread(ref.environmentId, ref.threadId));
  return [
    {
      id: CHANGE_ICON as T,
      label: icon ? "Change thread icon..." : "Set thread icon...",
      separatorBefore: true,
    },
  ];
}

/** Whether it was the entry above, which then opens. */
export function chooseIcon(id: string, ref: ScopedThreadRef): boolean {
  if (id !== CHANGE_ICON) return false;
  iconPickerDialog.open(ref);
  return true;
}
