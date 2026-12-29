import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { DownloadIcon } from "lucide-react";
import { useMemo, useState } from "react";

import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
  DialogTrigger,
} from "../../components/ui/dialog";
import {
  useQuietThreadProjection,
  useQuietThreadShell,
  useThreadHistory,
} from "../../state/entities";
import { useEnvironmentConnected } from "../../state/environments";
import { sharedText, threadDigest, threadFile } from "./shared";
import { stateNow } from "./summary";

type Props = { environment: EnvironmentId; thread: ThreadId; host: string };

export function SharedThread(props: Props) {
  return (
    <Dialog>
      <DialogTrigger render={<Button size="micro" variant="ghost" className="mx-1 mb-1" />}>
        <DownloadIcon /> Summary &amp; save
      </DialogTrigger>
      <DialogPopup>
        <DialogHeader>
          <DialogTitle>Shared thread summary</DialogTitle>
        </DialogHeader>
        <Contents {...props} />
      </DialogPopup>
    </Dialog>
  );
}

function Contents({ environment, thread, host }: Props) {
  const ref = scopeThreadRef(environment, thread);
  const messages = useQuietThreadProjection(ref)?.projection.messages;
  const shell = useQuietThreadShell(ref);
  const history = useThreadHistory(ref);
  const connected = useEnvironmentConnected(environment);
  const [failed, setFailed] = useState(false);
  const { entries, streaming } = useMemo(() => sharedText(messages ?? [], host), [messages, host]);
  const partial = history.hasMoreHistory || (history.gaps?.length ?? 0) > 0;
  const summary = [
    shell?.title,
    `Shared by ${host} · Thread ${thread}`,
    connected ? shell && stateNow(shell) : "Offline · Last loaded copy",
    partial && "Partial history. Load missing messages in the thread to include them.",
    streaming && "Replies in progress are omitted.",
    entries.length ? threadDigest(entries) : "No finished conversation text loaded.",
    "Loaded text only. Excludes attachments, tool output and context records.",
  ]
    .filter(Boolean)
    .join("\n\n");

  function save(transcript: boolean) {
    setFailed(false);
    try {
      const now = new Date();
      const file = threadFile(summary, transcript ? entries : [], now);
      const link = document.createElement("a");
      const url = URL.createObjectURL(new Blob([file], { type: "text/plain;charset=utf-8" }));
      window.setTimeout(() => URL.revokeObjectURL(url), 30_000);
      link.href = url;
      link.download = `shared-${transcript ? "thread" : "summary"}-${now.getTime()}.txt`;
      link.click();
    } catch {
      setFailed(true);
    }
  }

  return (
    <>
      <DialogPanel className="text-sm [overflow-wrap:anywhere]">
        <p className="whitespace-pre-wrap">{summary}</p>
        <p className="text-muted-foreground">
          Summarized on this device. Saved copies may contain sensitive text and remain after
          sharing ends.
        </p>
        {failed && <p role="alert">Couldn’t start the download. Try again.</p>}
      </DialogPanel>
      <DialogFooter className="flex-wrap">
        <Button variant="outline" disabled={!entries.length} onClick={() => save(false)}>
          Save summary
        </Button>
        <Button disabled={!entries.length} onClick={() => save(true)}>
          Save loaded conversation
        </Button>
      </DialogFooter>
    </>
  );
}
