import { useAtomValue } from "@effect/atom-react";
import { lazy, Suspense } from "react";

import { DialogWindow } from "../../components/DialogWindow";
import { handOffDialog } from "./menu";

// The app starts with this host, and few people open the dialog.
const HandOff = lazy(async () => ({ default: (await import("./HandOff")).HandOff }));

/** Mount it once. */
export function HandOffDialogHost() {
  const request = useAtomValue(handOffDialog.atom);
  if (request === null) return null;
  const close = () => handOffDialog.close(request);
  return (
    <DialogWindow key={request.id} onWindowClosed={close}>
      <Suspense fallback={null}>
        <HandOff threadRef={request.threadRef} close={close} />
      </Suspense>
    </DialogWindow>
  );
}
