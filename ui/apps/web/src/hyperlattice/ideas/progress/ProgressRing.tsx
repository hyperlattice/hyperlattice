import { memo } from "react";

import { SharedTooltipTrigger } from "~/components/ui/shared-tooltip";
import { cn } from "~/lib/utils";
import { useDisplayedProgress } from "./useProgressDisplay";
import {
  isEstimated,
  progressPhase,
  progressStatus,
  progressTooltip,
  type ProgressEstimate,
  type ProgressPhase,
  type ProgressThread,
} from "./progress";

const SIZE = 56;
const STROKE = 4;

export const ThreadProgress = memo(function ThreadProgress({ thread }: { thread: ProgressThread }) {
  const phase = progressPhase(thread);
  return phase === "idle" ? null : <ActiveProgress thread={thread} phase={phase} />;
});

function ActiveProgress({ thread, phase }: { thread: ProgressThread; phase: ProgressPhase }) {
  const { progress } = useDisplayedProgress(thread, phase);
  return progress ? <ProgressRing progress={progress} size={16} /> : null;
}

export type ProgressRingProps = {
  readonly progress: ProgressEstimate;
  readonly label?: string;
  readonly preview?: string;
  readonly size?: number;
  readonly className?: string;
};

function ringColor(progress: ProgressEstimate): string {
  if (progress.needsInput) return "oklch(0.72 0.16 55)";
  if (progress.phase === "done") return "oklch(0.7 0.14 150)";
  if (progress.phase === "failed") return "oklch(0.65 0.18 25)";
  return "oklch(0.62 0.18 300)";
}

export function ProgressRing({
  progress,
  label,
  preview,
  size = SIZE,
  className,
}: ProgressRingProps) {
  if (!progress.visible && progress.percent == null) return null;

  const percent = progress.percent;
  const shown = percent == null ? null : Math.round(percent);
  const compact = size < 48;
  const stroke = compact ? 7 : STROKE;
  const radius = (SIZE - stroke) / 2;
  const circumference = 2 * Math.PI * radius;
  const dash = (shown == null ? 0.28 : shown / 100) * circumference;
  const color = ringColor(progress);
  const status = progressStatus(progress);
  const heading = progress.hover.split("\n", 1)[0] ?? "";
  const suffix = ` · ${status}`;
  const threadName = heading.endsWith(suffix) ? heading.slice(0, -suffix.length) : heading;
  const name = label?.trim() || threadName || "Thread progress";
  const title = label || preview ? progressTooltip(name, progress, preview) : progress.hover;

  return (
    <SharedTooltipTrigger
      label={title}
      className="max-w-64 whitespace-pre-line wrap-anywhere motion-reduce:animate-none motion-reduce:transition-none"
      render={
        <span
          className={cn(
            "inline-flex shrink-0 flex-col items-center gap-1 rounded-sm focus-visible:ring-2 focus-visible:ring-ring",
            className,
          )}
          style={{ width: size }}
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={shown ?? undefined}
          aria-valuetext={status}
          aria-label={name}
          tabIndex={0}
        />
      }
    >
      <svg
        width={size}
        height={size}
        viewBox={`0 0 ${SIZE} ${SIZE}`}
        aria-hidden="true"
      >
        <circle
          cx={SIZE / 2}
          cy={SIZE / 2}
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeOpacity={0.16}
          strokeWidth={stroke}
        />
        <circle
          cx={SIZE / 2}
          cy={SIZE / 2}
          r={radius}
          fill="none"
          stroke={color}
          strokeWidth={stroke}
          strokeLinecap="round"
          strokeDasharray={`${dash} ${circumference}`}
          transform={`rotate(-90 ${SIZE / 2} ${SIZE / 2})`}
          className={
            progress.indeterminate && progress.phase === "working"
              ? "origin-center motion-safe:animate-spin"
              : undefined
          }
        />
        {compact ? (
          progress.needsInput || progress.phase === "failed" ? (
            <path d="M28 17v12 M28 38v1" stroke="currentColor" strokeWidth={6} strokeLinecap="round" />
          ) : progress.phase === "done" ? (
            <path d="m16 28 8 8 16-17" fill="none" stroke="currentColor" strokeWidth={5} />
          ) : null
        ) : (
          <text
            x={SIZE / 2}
            y={SIZE / 2 + 1}
            textAnchor="middle"
            dominantBaseline="middle"
            fill="currentColor"
            fontSize={11}
            fontWeight={650}
          >
            {shown == null ? "…" : `${isEstimated(progress) ? "≈" : ""}${shown}%`}
          </text>
        )}
      </svg>
      {label && !compact ? (
        <span className="max-w-full truncate text-xs">{label}</span>
      ) : null}
    </SharedTooltipTrigger>
  );
}
