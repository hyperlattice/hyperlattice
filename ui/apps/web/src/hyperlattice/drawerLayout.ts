export const MIN_DRAWER_HEIGHT = 180;

/** Below this width, the session list and split panes leave too few columns for a shell. */
export function compactTerminal(width: number): boolean {
  return width > 0 && width < 560;
}

export function terminalResizeKey(key: string, height: number, max: number): number | null {
  const min = Math.min(MIN_DRAWER_HEIGHT, max);
  switch (key) {
    case "ArrowUp":
      return Math.min(max, height + 32);
    case "ArrowDown":
      return Math.max(min, height - 32);
    case "Home":
      return min;
    case "End":
      return max;
    default:
      return null;
  }
}
