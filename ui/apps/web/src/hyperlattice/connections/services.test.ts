import { McpServerName, type McpServerConfig, suggestMcpServerName } from "@t3tools/contracts";
import * as Schema from "effect/Schema";
import { describe, expect, it } from "vite-plus/test";

import { configFor, isAdded, type Service, services } from "./services";

const at = (url: string, enabled = true): McpServerConfig => ({
  enabled,
  transport: { type: "http", url, headers: [] },
});
const service = (name: string): Service => services.find((entry) => entry.name === name)!;
const added = (servers: Record<string, McpServerConfig>) =>
  services.filter((entry) => isAdded(entry, servers)).map(({ name }) => name);

describe("the services on offer", () => {
  it("have different names that a server can be saved under", () => {
    const names = services.map(({ name }) => suggestMcpServerName(name, new Set()));
    expect(names).toEqual(services.map(({ name }) => name.toLowerCase()));
    expect(new Set(names).size).toBe(services.length);
    expect(names.filter((name) => !Schema.is(McpServerName)(name))).toEqual([]);
  });

  it("have a plain https address each, on a host of their own", () => {
    const urls = services.map(({ url }) => new URL(url));
    for (const url of urls) {
      expect(url.protocol).toBe("https:");
      expect([url.username, url.password, url.port, url.search, url.hash].join("")).toBe("");
    }
    expect(new Set(urls.map(({ host }) => host)).size).toBe(services.length);
  });

  it("say what agents can do there", () => {
    expect(services.filter(({ about }) => !about.endsWith("."))).toEqual([]);
    expect(service("Stripe").about).toContain("refund");
  });

  it("are saved as a server that is on, with no headers and no client", () => {
    expect(configFor(service("Linear"))).toEqual(at("https://mcp.linear.app/mcp"));
  });
});

describe("what is added already", () => {
  it("counts by address, whatever the server was named", () => {
    expect(added({ work: at("https://mcp.linear.app/mcp") })).toEqual(["Linear"]);
    expect(added({ linear: at("https://example.com/mcp") })).toEqual([]);
  });

  it("counts a narrower address, and a server that is off", () => {
    expect(
      added({
        a: at("https://mcp.stripe.com/"),
        b: at("https://mcp.supabase.com/mcp?project_ref=x&read_only=true"),
        c: at("https://mcp.sentry.dev/mcp/my-org", false),
      }),
    ).toEqual(["Sentry", "Supabase", "Stripe"]);
  });

  it("counts no command, no lookalike and no address that isn't known yet", () => {
    expect(
      added({
        a: {
          enabled: true,
          transport: {
            type: "stdio",
            command: "npx",
            args: ["mcp-remote", "https://mcp.linear.app/mcp"],
            env: [],
          },
        },
        b: at("https://mcp.linear.app.example.com/mcp"),
        c: at("https://example.com/mcp.notion.com"),
        d: at("${MCP_URL}"),
      }),
    ).toEqual([]);
  });

  it("covers everything that was added from here", () => {
    const servers = Object.fromEntries(services.map((entry) => [entry.name, configFor(entry)]));
    expect(added(servers)).toEqual(services.map(({ name }) => name));
  });
});
