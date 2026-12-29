import { GlobeIcon, PanelsTopLeftIcon, SquareTerminalIcon } from "lucide-react";
import { useState } from "react";
import {
  AntigravityIcon,
  CursorIcon,
  DevinIcon,
  type Icon,
  KiroIcon,
  OpenAI,
  TraeIcon,
  VisualStudioCode,
  VisualStudioCodeInsiders,
  Zed,
} from "../../components/Icons";
import gemini from "../../components/mcp/logos/gemini.png";
import chatgpt from "../../components/mcp/logos/chatgpt.png";
import claude from "../../components/mcp/logos/claude.png";
import type { App } from "./apps";

const icons: Record<string, Icon> = {
  cursor: CursorIcon,
  devin: DevinIcon,
  codex: OpenAI,
  vscode: VisualStudioCode,
  "vscode-insiders": VisualStudioCodeInsiders,
  "codex-cli": OpenAI,
  "cursor-agent": CursorIcon,
  "kiro-cli": KiroIcon,
  zed: Zed,
  antigravity: AntigravityIcon,
  kiro: KiroIcon,
  trae: TraeIcon,
};

export function AppIcon({
  app,
  className,
}: {
  app: Pick<App, "name" | "site" | "terminal"> & { id?: string };
  className: string;
}) {
  const [failed, setFailed] = useState(false);
  const logo =
    app.name === "Gemini" || app.id === "gemini-cli"
      ? gemini
      : app.name === "ChatGPT"
        ? chatgpt
        : app.name === "Claude" || app.id === "claude" || app.id === "claude-code"
          ? claude
          : null;
  if (logo) return <img alt="" src={logo} className={className} />;
  const key = [app.id, app.name.toLowerCase()].find(
    (name) => name !== undefined && Object.hasOwn(icons, name),
  );
  const Mark = key === undefined ? undefined : icons[key];
  if (Mark) return <Mark aria-hidden className={className} />;
  if (app.terminal) return <SquareTerminalIcon aria-hidden className={className} />;
  if (!app.site) return <PanelsTopLeftIcon aria-hidden className={className} />;
  if (failed) return <GlobeIcon aria-hidden className={className} />;
  return (
    <img
      alt=""
      referrerPolicy="no-referrer"
      className={className}
      src={`https://${app.site}/favicon.ico`}
      onError={() => setFailed(true)}
    />
  );
}
