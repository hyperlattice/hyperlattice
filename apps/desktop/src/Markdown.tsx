import { invoke } from "@tauri-apps/api/core";
import { type ComponentProps, memo, useState } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { CopyButton } from "./actions";

/** Agents and teammates write this text, so a click never leaves the page inside the app. */
function Link({ href, children }: ComponentProps<"a">) {
  const [problem, setProblem] = useState<string | null>(null);
  if (!href || !/^https?:/.test(href)) return <span className="file-link">{children}</span>;
  return (
    <a
      href={href}
      title={problem ?? href}
      onClick={(event) => {
        event.preventDefault();
        invoke("open_link", { url: href }).catch((error: unknown) => setProblem(String(error)));
      }}
      // A middle click would open the link in this window.
      onAuxClick={(event) => event.preventDefault()}
    >
      {children}
    </a>
  );
}

function textOf(node: React.ReactNode): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  return "";
}

const COMPONENTS: Components = {
  a: ({ href, children }) => <Link href={href}>{children}</Link>,
  // Loading an image would tell its server who reads this chat, and when.
  img: ({ src, alt }) => (
    <Link href={typeof src === "string" ? src : undefined}>{alt || "Image"}</Link>
  ),
  pre: ({ children }) => <div className="code-block">{children}</div>,
  code: ({ className, children }) => {
    const text = textOf(children);
    if (!className && !text.includes("\n")) return <code>{children}</code>;
    return (
      <>
        <div className="code-header">
          <span>{className?.replace("language-", "") ?? "text"}</span>
          <CopyButton text={text} label="Copy" />
        </div>
        <pre>
          <code>{text.replace(/\n$/, "")}</code>
        </pre>
      </>
    );
  },
  table: ({ children }) => (
    <div className="table">
      <table>{children}</table>
    </div>
  ),
};

const PLUGINS = [remarkGfm];

/** HTML in the text shows as text. */
export const Markdown = memo(function Markdown({ text }: { text: string }) {
  return (
    <div className="markdown">
      <ReactMarkdown remarkPlugins={PLUGINS} components={COMPONENTS}>
        {text}
      </ReactMarkdown>
    </div>
  );
});
