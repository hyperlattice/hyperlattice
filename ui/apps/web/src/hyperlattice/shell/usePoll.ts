import { isTauri } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";

import { describe } from "../links";
import { whileShown } from "../whileShown";

/**
 * `read` gets what it gave before. If that is still true, giving it back saves a render. It runs
 * at once when `asked` changes, and the old answer stays until the new one is here.
 */
export function usePoll<T>(
  read: (before: T | undefined) => Promise<T>,
  delay: number,
  asked?: string | number,
) {
  const [data, setData] = useState<T>();
  const [error, setError] = useState("");
  const latest = useRef(read);
  useEffect(() => {
    latest.current = read;
  });
  useEffect(() => {
    if (!isTauri()) return;
    let done = false;
    let before: T | undefined;
    const stop = whileShown(async () => {
      try {
        before = await latest.current(before);
        if (done) return;
        setData(before);
        setError("");
      } catch (e) {
        before = undefined;
        if (done) return;
        setError(describe(e));
        setData(undefined);
      }
    }, delay);
    return () => {
      done = true;
      stop();
    };
  }, [delay, asked]);
  return { data, error };
}
