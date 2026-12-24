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
import { type App, theApp } from "./apps";

/** Asks before an app goes, because you may have to sign in again to have it back. */
export function RemoveApp({
  app,
  close,
  onRemoved,
}: {
  /** Nothing is asked without one. */
  app: App | null;
  close: () => void;
  onRemoved?: () => void;
}) {
  const { busy, problem, run } = useAction();
  return (
    <AlertDialog open={app !== null} onOpenChange={(open) => !open && !busy && close()}>
      {app ? (
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>Remove {app.name}?</AlertDialogTitle>
            <AlertDialogDescription>
              {app.window
                ? "It leaves this list and goes on in its own window. Nothing in it changes."
                : `Its page closes and you are signed out of it here. ${
                    app.serves ? "Agents that run in it stop. " : ""
                  }Its threads stay where it keeps them.`}
            </AlertDialogDescription>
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
                void run(() => theApp.remove(app.id)).then((done) => {
                  if (!done) return;
                  close();
                  onRemoved?.();
                })
              }
            >
              {busy ? "Removing…" : "Remove"}
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      ) : null}
    </AlertDialog>
  );
}
