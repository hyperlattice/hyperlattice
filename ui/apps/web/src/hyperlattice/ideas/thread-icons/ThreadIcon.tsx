import {
  BookOpenIcon,
  BugIcon,
  CameraIcon,
  CoffeeIcon,
  FlaskConicalIcon,
  GlobeIcon,
  HammerIcon,
  HeartIcon,
  KeyIcon,
  LightbulbIcon,
  type LucideIcon,
  MonitorIcon,
  MusicIcon,
  PuzzleIcon,
  RocketIcon,
  SproutIcon,
  StarIcon,
} from "lucide-react";
import { useCallback, useSyncExternalStore } from "react";

import { cn } from "../../../lib/utils";
import {
  getThreadIcon,
  keyForThread,
  subscribeThreadIcons,
  type ThreadIconId,
} from "./threadIcons";

const ICONS: Record<ThreadIconId, LucideIcon> = {
  monitor: MonitorIcon,
  sprout: SproutIcon,
  rocket: RocketIcon,
  bug: BugIcon,
  "book-open": BookOpenIcon,
  "flask-conical": FlaskConicalIcon,
  music: MusicIcon,
  camera: CameraIcon,
  hammer: HammerIcon,
  globe: GlobeIcon,
  heart: HeartIcon,
  star: StarIcon,
  coffee: CoffeeIcon,
  key: KeyIcon,
  lightbulb: LightbulbIcon,
  puzzle: PuzzleIcon,
};

export function threadIconComponent(id: ThreadIconId): LucideIcon {
  return ICONS[id];
}

export function useThreadIcon(key: string): ThreadIconId | null {
  return useSyncExternalStore(
    useCallback((listener) => subscribeThreadIcons(listener, key), [key]),
    () => getThreadIcon(key),
    () => getThreadIcon(key),
  );
}

type ThreadIconProps = {
  className?: string;
} & (
  | { threadKey: string; environmentId?: never; threadId?: never }
  | { threadKey?: never; environmentId: string; threadId: string }
);

/** The chosen icon for this thread, or nothing. */
export function ThreadIcon({ className, ...ref }: ThreadIconProps) {
  const key =
    "threadKey" in ref && ref.threadKey !== undefined
      ? ref.threadKey
      : keyForThread(ref.environmentId, ref.threadId);
  const id = useThreadIcon(key);
  if (id === null) return null;
  const Icon = ICONS[id];
  return <Icon aria-hidden className={cn("size-3.5 shrink-0", className)} />;
}
