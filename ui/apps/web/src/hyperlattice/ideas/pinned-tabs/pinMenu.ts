import { isPinned, isReopenPaused } from "./pinnedTabs";

export const PIN_TAB_MENU_ID = "hyperlattice-pin-tab" as const;

export interface PinTabMenuItem {
  readonly id: typeof PIN_TAB_MENU_ID;
  readonly label: string;
}

export const PIN_TAB_MENU_LABEL = "Pin (reopens after a restart)";
export const UNPIN_TAB_MENU_LABEL = "Unpin";

/** Context-menu row for a preview tab. Pass the current pin state. */
export function pinTabMenuItem(pinned: boolean): PinTabMenuItem {
  return {
    id: PIN_TAB_MENU_ID,
    label: pinned ? UNPIN_TAB_MENU_LABEL : PIN_TAB_MENU_LABEL,
  };
}

export function pinTabMenuItemFor(threadKey: string, url: string): PinTabMenuItem {
  const pinned = isPinned(threadKey, url);
  if (!pinned && isReopenPaused(threadKey)) return { id: PIN_TAB_MENU_ID, label: "Pin" };
  return pinTabMenuItem(pinned);
}
