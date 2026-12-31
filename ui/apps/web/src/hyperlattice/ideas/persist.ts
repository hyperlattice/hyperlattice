/** Local JSON for Hyperlattice ideas. A broken or full store never throws. */
export function readJson<T>(key: string, fallback: T, parse: (value: unknown) => T | null): T {
  try {
    const raw = localStorage.getItem(key);
    if (raw == null) return fallback;
    return parse(JSON.parse(raw)) ?? fallback;
  } catch {
    return fallback;
  }
}

export function writeJson(key: string, value: unknown): void {
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // A full store only costs this preference until the next start.
  }
}

export function projectKey(environmentId: string, projectId: string): string {
  return `${environmentId}/${projectId}`;
}

export function threadKey(environmentId: string, threadId: string): string {
  return `${environmentId}/${threadId}`;
}
