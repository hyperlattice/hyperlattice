import {
  Bot,
  Brain,
  ChevronDown,
  ChevronRight,
  FileText,
  FolderInput,
  Globe,
  type LucideIcon,
  Search,
  SquarePen,
  SquareTerminal,
  Trash2,
  Wrench,
} from "lucide-react";
import { memo, useState } from "react";
import { Hunks } from "./DiffTab";
import type { ChatItem, ToolKind } from "./protocol";

/** Steps shown of a run of them while the agent works. */
const RECENT = 6;

export type Step = Extract<ChatItem, { kind: "tool" | "thought" }>;
type ToolStep = Extract<ChatItem, { kind: "tool" }>;

const LOOKS = {
  Read: { icon: FileText, done: "Read" },
  Edit: { icon: SquarePen, done: "Edited" },
  Delete: { icon: Trash2, done: "Deleted" },
  Move: { icon: FolderInput, done: "Moved" },
  Search: { icon: Search, done: "Searched" },
  Execute: { icon: SquareTerminal, done: "Ran" },
  Think: { icon: Brain, done: null },
  Fetch: { icon: Globe, done: "Fetched" },
  SwitchMode: { icon: Wrench, done: null },
  Other: { icon: Wrench, done: null },
} satisfies Record<ToolKind, { icon: LucideIcon; done: string | null }>;

/** Agents often start a command by going to its folder, which hides what it does. */
const CHANGE_FOLDER = /^cd\s+(?:"[^"]*"|'[^']*'|\S+)\s*(?:&&|;)\s*(?=\S)/;

function describeTool({ tool, name, about, files }: ToolStep) {
  const { done } = LOOKS[tool];
  const [file] = files;
  const what =
    tool === "Edit" && file
      ? files.length === 1
        ? file.path
        : `${file.path} and ${files.length - 1} more`
      : tool === "Execute"
        ? about.replace(CHANGE_FOLDER, "")
        : about;
  // Without an argument, only the tool's name says anything.
  return what === "" ? { verb: name, what: "" } : { verb: done ?? name, what };
}

const ToolRow = memo(function ToolRow({ step }: { step: ToolStep }) {
  const [open, setOpen] = useState(false);
  const { verb, what } = describeTool(step);
  const Icon = step.name === "Subagent" ? Bot : LOOKS[step.tool].icon;
  const added = step.files.reduce((sum, file) => sum + file.added, 0);
  const removed = step.files.reduce((sum, file) => sum + file.removed, 0);
  const changed = step.files.filter((file) => file.hunks.length > 0);
  const expandable = step.output !== "" || changed.length > 0;
  const label = (
    <>
      <Icon className={step.status === "Failed" ? "icon failed" : "icon"} aria-hidden="true" />
      <span className="label">
        <span className="verb">{verb}</span> {what}
      </span>
      {step.status === "Failed" && <span className="hidden">failed</span>}
      {added + removed > 0 && (
        <span className="counts">
          <span className="added">+{added}</span> <span className="removed">−{removed}</span>
        </span>
      )}
    </>
  );
  if (!expandable) {
    return (
      <div className="step" title={what}>
        {label}
      </div>
    );
  }
  return (
    <div>
      <button
        type="button"
        className="step"
        title={what}
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        {label}
      </button>
      {open && (
        <div className="step-detail">
          {changed.map((file) => (
            <div key={file.path} className="step-file">
              {step.files.length > 1 && <p className="path">{file.path}</p>}
              <Hunks hunks={file.hunks} />
            </div>
          ))}
          {step.output !== "" && changed.length === 0 && <pre>{step.output}</pre>}
        </div>
      )}
    </div>
  );
});

const ThoughtRow = memo(function ThoughtRow({ text }: { text: string }) {
  const [open, setOpen] = useState(false);
  return (
    <div>
      <button
        type="button"
        className="step"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        <Brain className="icon" aria-hidden="true" />
        <span className="label">
          <span className="verb">Thought</span> {text.replace(/[*_`#]/g, "").trim()}
        </span>
      </button>
      {open && <p className="step-detail prose">{text.trim()}</p>}
    </div>
  );
});

export function StepRow({ step }: { step: Step }) {
  return step.kind === "tool" ? <ToolRow step={step} /> : <ThoughtRow text={step.text} />;
}

/** What an agent did between two things it said. */
export function WorkGroup({ steps, all }: { steps: Step[]; all: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const hidden = all || expanded ? 0 : Math.max(0, steps.length - RECENT);
  return (
    <div className="work">
      {hidden > 0 && (
        <Disclosure open={false} onToggle={() => setExpanded(true)}>
          {hidden} earlier {hidden === 1 ? "step" : "steps"}
        </Disclosure>
      )}
      {steps.slice(hidden).map((step) => (
        <StepRow key={step.seq} step={step} />
      ))}
    </div>
  );
}

export function Disclosure({
  open,
  onToggle,
  children,
}: {
  open: boolean;
  onToggle: () => void;
  children: React.ReactNode;
}) {
  const Chevron = open ? ChevronDown : ChevronRight;
  return (
    <button type="button" className="disclosure" aria-expanded={open} onClick={onToggle}>
      <span>{children}</span>
      <Chevron aria-hidden="true" />
    </button>
  );
}
