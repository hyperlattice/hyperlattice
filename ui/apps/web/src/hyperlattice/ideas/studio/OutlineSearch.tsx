import { ChevronDownIcon, ChevronUpIcon } from "lucide-react";
import { useMemo, useState } from "react";
import { Button } from "../../../components/ui/button";
import { Input } from "../../../components/ui/input";
import type { StudioHeading } from "./outline";

export function OutlineSearch(props: {
  headings: readonly StudioHeading[];
  preview: boolean;
  onJump: (heading: StudioHeading) => void;
  onClose: () => void;
}) {
  const { headings, preview } = props;
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const entries = useMemo(() => headings.map((heading, i) => ({
    heading,
    number: i + 1,
    label: heading.label.toLowerCase(),
  })).filter(({ heading }) => !preview || heading.fragment), [headings, preview]);
  const needle = query.trim().toLowerCase();
  const matches = useMemo(
    () => needle ? entries.filter(({ label }) => label.includes(needle)) : entries,
    [entries, needle],
  );
  const active = matches[index];
  const step = (delta: number) => {
    if (matches.length) setIndex((i) => (i + delta + matches.length) % matches.length);
  };
  return (
    <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1">
      <div className="min-w-32 flex-1">
        <Input
          autoFocus
          size="compact"
          aria-label="Search headings"
          aria-keyshortcuts="ArrowUp ArrowDown Enter Escape"
          placeholder="Search headings"
          title="Up/down to browse, Enter to jump, Escape to close"
          value={query}
          onChange={(event) => {
            setQuery(event.currentTarget.value);
            setIndex(0);
          }}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing || event.keyCode === 229) return;
            if (!["ArrowDown", "ArrowUp", "Enter", "Escape"].includes(event.key)) return;
            event.preventDefault();
            event.stopPropagation();
            if (event.key === "Escape") props.onClose();
            else if (event.key === "Enter") {
              if (active) props.onJump(active.heading);
            } else step(event.key === "ArrowDown" ? 1 : -1);
          }}
        />
      </div>
      <Button type="button" variant="ghost" size="icon-xs" aria-label="Previous heading"
        disabled={matches.length < 2} onClick={() => step(-1)}>
        <ChevronUpIcon />
      </Button>
      <Button type="button" variant="ghost" size="icon-xs" aria-label="Next heading"
        disabled={matches.length < 2} onClick={() => step(1)}>
        <ChevronDownIcon />
      </Button>
      <div role="status" aria-atomic="true" className="flex min-w-0 basis-full items-center gap-2">
        {active ? (
          <>
            <span className="shrink-0 tabular-nums text-muted-foreground">
              {index + 1} of {matches.length}
            </span>
            <button
              type="button"
              className="min-w-0 truncate py-1 text-left hover:underline"
              title={active.heading.label}
              onClick={() => props.onJump(active.heading)}
            >
              Jump to #{active.number} · H{active.heading.level} {active.heading.label}
            </button>
          </>
        ) : <span className="text-muted-foreground">No matching headings</span>}
      </div>
    </div>
  );
}
