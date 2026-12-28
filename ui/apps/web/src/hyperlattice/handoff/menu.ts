import type { ContextMenuItem, ScopedThreadRef } from "@t3tools/contracts";

import { createThreadDialog } from "../../components/chat/threadOverlayRetention";
import { readThreadShell } from "../../state/entities";
import { readPrimaryEnvironmentId } from "../../state/environments";
import { readLinks } from "../links";
import { othersDevices } from "./access";

const HAND_OFF = "people-hand-off";

export const handOffDialog = createThreadDialog("hyperlattice:hand-off");

/** Passes a thread of this computer on. Nothing while you are connected with nobody. */
export function handOffMenu<T extends string>(ref: ScopedThreadRef): ContextMenuItem<T>[] {
  if (ref.environmentId !== readPrimaryEnvironmentId() || !readThreadShell(ref)) return [];
  if (othersDevices(readLinks()).length === 0) return [];
  return [{ id: HAND_OFF as T, label: "Hand off to…", separatorBefore: true }];
}

/** Whether it was the entry above, which then opens. */
export function chooseHandOff(id: string, ref: ScopedThreadRef): boolean {
  if (id !== HAND_OFF) return false;
  handOffDialog.open(ref);
  return true;
}
