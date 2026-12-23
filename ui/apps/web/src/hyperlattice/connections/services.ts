import type { McpServerConfig } from "@t3tools/contracts";

import { configOf, draftOf } from "../../components/settings/mcpServerForm.logic";

export type Service = {
  /** What the service is called. Its server is saved under this name, as McpServerName allows it. */
  name: string;
  /** The remote MCP server that the service itself runs. */
  url: string;
  /** What agents can do with it. */
  about: string;
};

/**
 * Services whose own remote MCP server lets the app sign in: with OAuth, a client that registers
 * itself, and a page on this computer to return to. Each was checked in the service's own
 * documentation, named above it, and in the sign-in metadata that its server publishes.
 *
 * Not here, because the app can't sign in: GitHub (no client registration), Figma and Vercel
 * (only clients that they approved).
 */
export const services: readonly Service[] = [
  // https://linear.app/docs/mcp
  {
    name: "Linear",
    url: "https://mcp.linear.app/mcp",
    about: "Find, create and change issues, projects and comments.",
  },
  // https://developers.notion.com/guides/mcp/get-started-with-mcp
  {
    name: "Notion",
    url: "https://mcp.notion.com/mcp",
    about: "Search, read and change the pages you can open.",
  },
  // https://support.atlassian.com/atlassian-rovo-mcp-server/docs/getting-started-with-the-atlassian-remote-mcp-server/
  {
    name: "Atlassian",
    url: "https://mcp.atlassian.com/v2/mcp",
    about: "Read and change Jira work items and Confluence pages. Can delete in Jira.",
  },
  // https://mcp.sentry.dev
  {
    name: "Sentry",
    url: "https://mcp.sentry.dev/mcp",
    about: "Look into errors, triage issues and manage projects.",
  },
  // https://posthog.com/docs/model-context-protocol
  {
    name: "PostHog",
    url: "https://mcp.posthog.com/mcp",
    about: "Read product data. Can change or delete feature flags, experiments and surveys.",
  },
  // https://supabase.com/docs/guides/ai-tools/mcp
  {
    name: "Supabase",
    url: "https://mcp.supabase.com/mcp",
    about: "Run SQL and manage projects. Can change or delete the data in your databases.",
  },
  // https://neon.com/docs/ai/neon-mcp-server
  {
    name: "Neon",
    url: "https://mcp.neon.tech/mcp",
    about: "Run SQL and manage projects. Can delete data, and whole projects.",
  },
  // https://developers.cloudflare.com/agents/model-context-protocol/mcp-servers-for-cloudflare/
  {
    name: "Cloudflare",
    url: "https://mcp.cloudflare.com/mcp",
    about: "Use the whole Cloudflare API. Can change or delete DNS records, Workers and storage.",
  },
  // https://docs.stripe.com/mcp
  {
    name: "Stripe",
    url: "https://mcp.stripe.com",
    about: "Real money. Can refund payments, cancel subscriptions and change prices.",
  },
];

const hostOf = (url: string) => (URL.canParse(url) ? new URL(url).host : null);

/**
 * Whether one of the servers already is this service's, whatever it was named. Each service has a
 * host just for its MCP server, and what follows only narrows it, such as `?read_only=true`.
 */
export const isAdded = (service: Service, servers: Readonly<Record<string, McpServerConfig>>) =>
  Object.values(servers).some(
    ({ transport }) => transport.type === "http" && hostOf(transport.url) === hostOf(service.url),
  );

/** What "Add server" would save for the address. */
export const configFor = ({ name, url }: Service): McpServerConfig =>
  configOf(draftOf(name, { type: "http", url, headers: [] }));
