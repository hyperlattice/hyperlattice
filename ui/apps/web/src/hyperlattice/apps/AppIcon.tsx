import { GlobeIcon, PanelsTopLeftIcon } from "lucide-react";
import { useState } from "react";
import { CursorIcon, DevinIcon, OpenAI, type Icon } from "../../components/Icons";
import gemini from "../../components/mcp/logos/gemini.png";
import chatgpt from "../../components/mcp/logos/chatgpt.png";
import claude from "../../components/mcp/logos/claude.png";
import type { App } from "./apps";

const icons: Record<string, Icon> = {
  cursor: CursorIcon,
  devin: DevinIcon,
  codex: OpenAI,
};

export function AppIcon({
  app,
  className,
}: {
  app: Pick<App, "name" | "site">;
  className: string;
}) {
  const [failed, setFailed] = useState(false);
  const logo =
    app.name === "Gemini"
      ? gemini
      : app.name === "ChatGPT"
        ? chatgpt
        : app.name === "Claude"
          ? claude
          : null;
  if (logo) return <img alt="" src={logo} className={className} />;
  const Mark = icons[app.name.toLowerCase()];
  if (Mark && Object.hasOwn(icons, app.name.toLowerCase()))
    return <Mark aria-hidden className={className} />;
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
