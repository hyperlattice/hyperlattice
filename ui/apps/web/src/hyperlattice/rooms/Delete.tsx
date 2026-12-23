import type { Room } from "@t3tools/contracts";
import type { ReactNode } from "react";

import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../../components/ui/alert-dialog";
import { Button } from "../../components/ui/button";
import { useAction } from "../links";
import { Problem } from "../people/parts";
import { theRoom } from "./rooms";

/** Asks before something goes. */
export function Delete<Thing extends { name: string }>({
  what,
  remove,
  close,
  onDeleted,
  children,
}: {
  /** Nothing is asked without one. */
  what: Thing | null;
  remove: (what: Thing) => Promise<unknown>;
  close: () => void;
  onDeleted?: (what: Thing) => void;
  /** What happens then. */
  children: ReactNode;
}) {
  const { busy, problem, run } = useAction();
  return (
    <AlertDialog open={what !== null} onOpenChange={(open) => !open && !busy && close()}>
      {what ? (
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete {what.name}?</AlertDialogTitle>
            <AlertDialogDescription>{children}</AlertDialogDescription>
            <Problem>{problem}</Problem>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose disabled={busy} render={<Button variant="outline" />}>
              Cancel
            </AlertDialogClose>
            <Button
              variant="destructive"
              disabled={busy}
              onClick={() =>
                void run(() => remove(what)).then((done) => {
                  if (!done) return;
                  close();
                  onDeleted?.(what);
                })
              }
            >
              {busy ? "Deleting…" : "Delete"}
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      ) : null}
    </AlertDialog>
  );
}

export const DeleteRoom = ({
  room,
  ...rest
}: {
  room: Room | null;
  close: () => void;
  onDeleted: (room: Room) => void;
}) => (
  <Delete what={room} remove={({ id }) => theRoom.remove(id)} {...rest}>
    Its messages are deleted on this computer. Its bots stay here for other chats, and keep what
    they were sent.
  </Delete>
);
