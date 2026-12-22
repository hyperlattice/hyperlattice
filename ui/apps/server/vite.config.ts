// oxlint-disable-next-line effecttsgo/node-builtin-import -- The bundle embeds these files as text.
import * as NodeFS from "node:fs";
// oxlint-disable-next-line effecttsgo/node-builtin-import -- The bundle embeds these files as text.
import * as NodePath from "node:path";
import { defineConfig } from "vite-plus";

import { isExternalCliDependency, shouldBundleCliDependency } from "../../scripts/lib/cli-external-packages.ts";
import { rebrand } from "../web/vite/rebrand.ts";

const sourceDir = NodePath.join(import.meta.dirname, "src");
const embedded = (text: string) => JSON.stringify(rebrand(text));
const serverAssets = Object.fromEntries(
  NodeFS.globSync("**/*.raw.{html,js,mjs,cjs}", { cwd: sourceDir })
    .sort()
    .map((file) => [
      file.replaceAll("\\", "/"),
      rebrand(NodeFS.readFileSync(NodePath.join(sourceDir, file), "utf8")),
    ]),
);

/** Upstream's server, without its cloud account service, telemetry channel and single executable. */
export default defineConfig({
  pack: {
    plugins: [
      {
        name: "hyperlattice:rebrand",
        transform(code: string, id: string) {
          if (!/[/\\](?:apps[/\\]server|packages[/\\][\w-]+)[/\\]src[/\\]/.test(id)) return;
          const renamed = rebrand(code);
          return renamed === code ? undefined : { code: renamed, map: null };
        },
      },
    ],
    entry: ["src/bin.ts", "src/claude-history-worker.ts"],
    outDir: "dist",
    sourcemap: false,
    minify: true,
    clean: true,
    outputOptions: { charset: "ascii", keepNames: true },
    // jsonc-parser's UMD main requires its own files at runtime, which the bundle cannot follow.
    alias: { "jsonc-parser": "jsonc-parser/lib/esm/main.js" },
    deps: {
      alwaysBundle: shouldBundleCliDependency,
      neverBundle: isExternalCliDependency,
      onlyBundle: false,
    },
    banner: { js: "#!/usr/bin/env node\n" },
    define: {
      __T3CODE_SERVER_ASSETS__: JSON.stringify(serverAssets),
      __T3CODE_PI_MCP_EXTENSION__: embedded(
        NodeFS.readFileSync(
          NodePath.join(import.meta.dirname, "../../packages/provider-pi/src/server/mcpExtension.ts"),
          "utf8",
        ),
      ),
      __T3CODE_BUILD_CHANNEL__: '"latest"',
      __T3CODE_TELEMETRY_CHANNEL__: '"dev"',
      __T3CODE_BUILD_RELAY_URL__: '""',
      __T3CODE_BUILD_CLERK_PUBLISHABLE_KEY__: '""',
      __T3CODE_BUILD_CLERK_CLI_OAUTH_CLIENT_ID__: '""',
      __T3CODE_BUILD_RELAY_CLIENT_OTLP_TRACES_URL__: '""',
      __T3CODE_BUILD_RELAY_CLIENT_OTLP_TRACES_DATASET__: '""',
      __T3CODE_BUILD_RELAY_CLIENT_OTLP_TRACES_TOKEN__: '""',
    },
  },
});
