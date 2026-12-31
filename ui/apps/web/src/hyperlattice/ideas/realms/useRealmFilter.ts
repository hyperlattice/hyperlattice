import { useMemo, useSyncExternalStore } from "react";

import { projectKey } from "../persist";
import { getSnapshot, type RealmsState, subscribe } from "./realms";

export const useRealms = () => useSyncExternalStore(subscribe, getSnapshot);

export type RealmProject = {
  environmentId: string;
  projectId?: string;
  id?: string;
};

export type RealmProjectGroup = RealmProject & {
  memberProjectRefs?: readonly { environmentId: string; projectId: string }[];
};

type Filter = Pick<RealmsState, "selectedRealmId" | "projectRealm">;

function matches(item: RealmProjectGroup, { selectedRealmId, projectRealm }: Filter): boolean {
  if (selectedRealmId === null) return true;
  if (item.memberProjectRefs?.length) {
    return item.memberProjectRefs.some(
      (ref) => projectRealm[projectKey(ref.environmentId, ref.projectId)] === selectedRealmId,
    );
  }
  const id = item.projectId ?? item.id;
  if (typeof item.environmentId !== "string" || typeof id !== "string") return true;
  return projectRealm[projectKey(item.environmentId, id)] === selectedRealmId;
}

/** A group stays if any of its projects is in the chosen realm. */
export function itemInSelectedRealm(item: RealmProjectGroup): boolean {
  return matches(item, getSnapshot());
}

function filterItems<T extends RealmProjectGroup>(items: readonly T[], state: Filter): T[] {
  if (state.selectedRealmId === null) return items as T[];
  return items.filter((item) => matches(item, state));
}

export function filterByRealm<T extends RealmProjectGroup>(items: readonly T[]): T[] {
  return filterItems(items, getSnapshot());
}

export function useRealmFilter<T extends RealmProjectGroup>(items: readonly T[]): T[] {
  const { selectedRealmId, projectRealm } = useRealms();
  return useMemo(
    () => filterItems(items, { selectedRealmId, projectRealm }),
    [items, selectedRealmId, projectRealm],
  );
}
