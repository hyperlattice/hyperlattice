import { useSyncExternalStore } from "react";

export type HistoryDirection = "back" | "forward";

function subscribeToNavigationHistory(onChange: () => void): () => void {
  const { navigation } = window as Partial<Pick<Window, "navigation">>;
  navigation?.addEventListener("currententrychange", onChange);
  return () => navigation?.removeEventListener("currententrychange", onChange);
}

export function canNavigateHistory(direction: HistoryDirection): boolean {
  const { navigation } = window as Partial<Pick<Window, "navigation">>;
  if (!navigation) return true;
  return direction === "back" ? navigation.canGoBack : navigation.canGoForward;
}

export function navigateHistory(direction: HistoryDirection) {
  if (direction === "back") window.history.back();
  else window.history.forward();
}

/** Without the Navigation API, which older WebKit lacks, both directions stay available. */
export function useCanNavigateHistory(direction: HistoryDirection): boolean {
  return useSyncExternalStore(subscribeToNavigationHistory, () => canNavigateHistory(direction));
}
