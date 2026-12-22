import { type ReactNode, useEffect, useRef, useState } from "react";
import { daemon, describe } from "./daemon";
import { linkTo, type Target } from "./links";
import type { LoopAction, LoopId } from "./protocol";

const COPIED_MS = 2000;

type Progress =
  | { kind: "idle" }
  | { kind: "busy" }
  | { kind: "done"; message: string }
  | { kind: "failed"; message: string };

/** Runs one thing a person asked for. What `run` resolves to is shown as its result. */
export function useAction() {
  const [progress, setProgress] = useState<Progress>({ kind: "idle" });
  const run = async (action: () => Promise<string | undefined>) => {
    setProgress({ kind: "busy" });
    try {
      const message = await action();
      setProgress(message ? { kind: "done", message } : { kind: "idle" });
      return true;
    } catch (error) {
      setProgress({ kind: "failed", message: describe(error) });
      return false;
    }
  };
  return { progress, busy: progress.kind === "busy", run };
}

/** Belongs right next to the control that started the action. */
export function Outcome({ of }: { of: Progress }) {
  return (
    <>
      <span className="outcome" role="status">
        {of.kind === "done" && of.message}
      </span>
      {of.kind === "failed" && (
        <span className="outcome failed" role="alert">
          {of.message}
        </span>
      )}
    </>
  );
}

type Intent = { loop_id: LoopId; action: LoopAction };

/**
 * Changes loops. `key` says what the person wants. Asking for the same thing again after a
 * failure sends the same request, so it counts once even if the first one did arrive.
 */
export function useAct() {
  const { run, ...rest } = useAction();
  const last = useRef<{ key: string; request: string; intent: Intent } | null>(null);
  const act = (key: string, make: () => Intent) => {
    if (last.current?.key !== key) {
      last.current = { key, request: crypto.randomUUID(), intent: make() };
    }
    const { request, intent } = last.current;
    return run(async () => {
      await daemon.act({ request, ...intent });
      last.current = null;
      return undefined;
    });
  };
  return { ...rest, act };
}

/** A button for something that can't be undone. It asks first. */
export function ConfirmButton({
  label,
  question,
  confirm,
  disabled = false,
  onConfirm,
}: {
  label: string;
  question: ReactNode;
  confirm: string;
  disabled?: boolean;
  onConfirm: () => void;
}) {
  const [asking, setAsking] = useState(false);
  const cancel = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (asking) cancel.current?.focus();
  }, [asking]);

  if (!asking) {
    return (
      <button type="button" disabled={disabled} onClick={() => setAsking(true)}>
        {label}
      </button>
    );
  }
  return (
    <div className="confirm" role="group" aria-label={label}>
      <span>{question}</span>
      <button ref={cancel} type="button" onClick={() => setAsking(false)}>
        Cancel
      </button>
      <button
        type="button"
        className="danger"
        disabled={disabled}
        onClick={() => {
          setAsking(false);
          onConfirm();
        }}
      >
        {confirm}
      </button>
    </div>
  );
}

export function CopyButton({ text, label }: { text: string; label: string }) {
  const [result, setResult] = useState<string | null>(null);
  useEffect(() => {
    if (!result) return;
    const timer = setTimeout(() => setResult(null), COPIED_MS);
    return () => clearTimeout(timer);
  }, [result]);
  const copy = () =>
    navigator.clipboard.writeText(text).then(
      () => setResult("Copied"),
      () => setResult("Could not copy"),
    );
  return (
    <button type="button" className="copy" onClick={() => void copy()}>
      <span aria-live="polite">{result ?? label}</span>
    </button>
  );
}

export function CopyLink({ to }: { to: Target }) {
  return <CopyButton text={linkTo(to)} label="Copy link" />;
}
