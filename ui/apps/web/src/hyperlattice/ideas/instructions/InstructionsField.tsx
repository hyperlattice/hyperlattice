import { useCallback, useEffect, useId, useRef, useState } from "react";

import { Button } from "../../../components/ui/button";
import { Label } from "../../../components/ui/label";
import { Switch } from "../../../components/ui/switch";
import { Textarea } from "../../../components/ui/textarea";
import {
  flushInstructions,
  hasPendingInstructions,
  readSettings,
  stageInstructions,
  STORAGE_KEY,
  writeInstructions,
} from "./instructions";

const PLACEHOLDER = "For example, reply in French and keep code comments in English.";

/** Project rules for the first message of each new thread. Kept on this device only. */
export function InstructionsField({
  projectKey,
  checkout,
}: {
  readonly projectKey: string;
  readonly checkout?: string | null;
}) {
  const id = useId();
  const [{ text: value, enabled }, setSettings] = useState(() => readSettings(projectKey));
  const timer = useRef<number | undefined>(undefined);
  const [cleared, setCleared] = useState("");
  const [failed, setFailed] = useState(() => hasPendingInstructions(projectKey));

  const length = value.trim().length;

  const flush = useCallback(() => {
    if (timer.current === undefined) return;
    window.clearTimeout(timer.current);
    timer.current = undefined;
    setFailed(!flushInstructions(projectKey));
  }, [projectKey]);

  useEffect(() => {
    window.addEventListener("pagehide", flush);
    return () => {
      window.removeEventListener("pagehide", flush);
      flush();
    };
  }, [flush]);

  useEffect(() => {
    function refresh(event: StorageEvent) {
      if (event.key !== STORAGE_KEY && event.key !== null) return;
      if (hasPendingInstructions(projectKey)) return;
      const next = readSettings(projectKey);
      if (next.text === value && next.enabled === enabled) return;
      setSettings(next);
      setCleared("");
      setFailed(false);
    }
    window.addEventListener("storage", refresh);
    return () => window.removeEventListener("storage", refresh);
  }, [projectKey, value, enabled]);

  function update(text: string) {
    const next = { text, enabled };
    setCleared("");
    setSettings(next);
    stageInstructions(projectKey, next);
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(flush, 300);
  }

  function save(text: string, checked: boolean) {
    window.clearTimeout(timer.current);
    timer.current = undefined;
    setSettings({ text, enabled: checked });
    setFailed(!writeInstructions(projectKey, text, checked));
  }

  return (
    <div className="flex flex-col gap-1.5" data-project-instructions="">
      <div className="flex items-center justify-between gap-2">
        <Label htmlFor={id} className="break-all">
          Project instructions{checkout ? ` · ${checkout}` : ""}
        </Label>
        <Switch
          id={id}
          size="sm"
          checked={enabled}
          onCheckedChange={(checked) => void save(value, checked)}
        />
      </div>
      {enabled && (
        <>
          <p id={`${id}-hint`} className="text-muted-foreground text-xs leading-4">
            Instructions are sent with the first message of each new thread.
          </p>
          <Textarea
            aria-label={checkout ? `Instructions for ${checkout}` : "Project instructions"}
            aria-describedby={`${id}-hint`}
            rows={4}
            value={value}
            placeholder={PLACEHOLDER}
            onChange={(event) => update(event.target.value)}
            onBlur={flush}
          />
          <div className="flex items-center justify-between gap-2 text-xs text-muted-foreground">
            <span>
              {length ? `${length} ${length === 1 ? "character" : "characters"}` : "No instructions"}
            </span>
            <Button
              type="button"
              variant="ghost"
              size="xs"
              disabled={!cleared && !value}
              onClick={() => {
                save(cleared, enabled);
                setCleared(value);
              }}
            >
              {cleared ? "Undo clear" : "Clear"}
            </Button>
          </div>
        </>
      )}
      {failed && (
        <div role="alert" className="flex items-center justify-between gap-2 text-xs text-destructive">
          Changes couldn’t be saved. They apply only in this window until you reload or close it.
          <Button type="button" variant="ghost" size="xs" onClick={() => save(value, enabled)}>
            Retry
          </Button>
        </div>
      )}
    </div>
  );
}
