import { writeTextToClipboard } from "../../hooks/useCopyToClipboard";
import { usePrimarySettings } from "../../hooks/useSettings";
import { usePrimaryEnvironmentId } from "../../state/environments";

/** Subscribe once for a list, even when it contains thousands of messages. */
export function useMessageDisplay() {
  const environment = usePrimaryEnvironmentId() ?? undefined;
  const format = usePrimarySettings((settings) => settings.timestampFormat);
  return { environment, format };
}

export function copyMessage(text: string) {
  void writeTextToClipboard(text).catch((error: unknown) => console.error(error));
}
