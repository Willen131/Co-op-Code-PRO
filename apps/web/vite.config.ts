// @effect-diagnostics-next-line nodeBuiltinImport:off -- Vite config runs before any Effect runtime.
import * as NodeFS from "node:fs";
import * as NodeZlib from "node:zlib";

import react from "@vitejs/plugin-react";
import { tanstackRouter } from "@tanstack/router-plugin/vite";
import compression from "compression";
import { playwright } from "vite-plus/test/browser-playwright";
import { defineProject, type TestProjectInlineConfiguration } from "vite-plus/test/config";
import "vite-plus/test/config";
import { defineConfig, type Connect, type Plugin } from "vite-plus";
import pkg from "./package.json" with { type: "json" };
import pdfjsPkg from "pdfjs-dist/package.json" with { type: "json" };

import * as HostProcess from "@coop-code/shared/HostProcess";
import {
  DEV_PROXIED_ORIGIN_PRESERVING_PREFIXES,
  DEV_PROXIED_PATH_PREFIXES,
} from "@coop-code/shared/devProxy";

import { loadRepoEnv } from "../../scripts/lib/public-config";
import { resolveTaggedSourceVersion } from "../../scripts/lib/tagged-source-version";
import { thirdPartyLicensesPlugin } from "../../scripts/lib/third-party-licenses";
import { tailwindPlugins } from "./vite/tailwind";
import { CPP_MACRO_GROUP, WEB_CODE_SPLITTING_GROUPS } from "./vite/webChunks";
import { shikiAssetsPlugin } from "./vite/shikiAssets";
import { warmBundledDevPlugin } from "./vite/warmBundledDev";
import { formatAppDisplayName, resolveWebAppStageLabel } from "./src/branding.logic";

const repoEnv = loadRepoEnv();
Object.assign(process.env, repoEnv);

// Signal single-origin dev explicitly; loadRepoEnv can restore deleted URL keys from .env.
const isSingleOriginDev = process.env.COOP_CODE_SINGLE_ORIGIN_DEV === "1";

const port = Number(process.env.PORT ?? 5733);
const explicitHost = process.env.HOST?.trim();
const host = explicitHost || "localhost";
const configuredWsUrl = isSingleOriginDev ? undefined : process.env.VITE_WS_URL?.trim();
const configuredHttpUrl = isSingleOriginDev ? undefined : process.env.VITE_HTTP_URL?.trim();
const configuredHostedAppChannel = process.env.VITE_HOSTED_APP_CHANNEL?.trim() || "";
const configuredReleaseChannel =
  process.env.COOP_CODE_BUILT_DEV === "1" ? "dev" : process.env.VITE_RELEASE_CHANNEL?.trim() || "";
const configuredDesktopUpdateRepository =
  process.env.COOP_CODE_DESKTOP_UPDATE_REPOSITORY?.trim() ||
  process.env.GITHUB_REPOSITORY?.trim() ||
  "";
const configuredFeatureSecrets = process.env.COOP_CODE_FEATURE_SECRETS?.trim() || "";
const configuredHostedAppUrl = (() => {
  const explicitHostedAppUrl = process.env.VITE_HOSTED_APP_URL?.trim();
  if (explicitHostedAppUrl) {
    return explicitHostedAppUrl;
  }
  if (process.env.VERCEL_ENV === "production" && process.env.VERCEL_PROJECT_PRODUCTION_URL) {
    return `https://${process.env.VERCEL_PROJECT_PRODUCTION_URL}`;
  }
  if (process.env.VERCEL_URL) {
    return `https://${process.env.VERCEL_URL}`;
  }
  return undefined;
})();
function resolveBuildSourcemap(rawValue: string | undefined): boolean | "hidden" {
  const normalized = rawValue?.trim().toLowerCase();
  if (normalized === "0" || normalized === "false" || normalized === "off" || normalized === "no") {
    return false;
  }
  return normalized === "hidden" ? "hidden" : true;
}

// `vp run dev --share --built` rebuilds on every change. The license manifest
// is about 2 s of each build, and nothing in that mode reads it.
const builtDev = process.env.COOP_CODE_BUILT_DEV === "1";

const bundledDevEnv = process.env.COOP_CODE_BUNDLED_DEV?.trim().toLowerCase();
const bundledDev = bundledDevEnv === "1" || bundledDevEnv === "true";

// Bundled dev and `build --watch` pass Rolldown `exclude` but not Vite's default `ignored`, so
// they watch node_modules. Those files are pnpm-store hardlinks shared by every worktree, so each
// `vp i` or worktree removal elsewhere rebuilds every long-running server and leaks native memory.
const rolldownWatchExclude = [/[\\/]node_modules[\\/]/];

const SHARED_FAKE_TIMERS = {
  toFake: [
    "setTimeout",
    "clearTimeout",
    "setInterval",
    "clearInterval",
    "Date",
    "performance",
    "requestAnimationFrame",
    "cancelAnimationFrame",
  ] as (
    | "setTimeout"
    | "clearTimeout"
    | "setInterval"
    | "clearInterval"
    | "Date"
    | "performance"
    | "requestAnimationFrame"
    | "cancelAnimationFrame"
  )[],
};

const unitTestProject = {
  extends: true,
  test: {
    name: "unit",
    include: ["src/**/*.test.{ts,tsx}"],
    exclude: ["src/**/*.browser.test.{ts,tsx}"],
    hookTimeout: 15_000,
    testTimeout: 15_000,
    fakeTimers: SHARED_FAKE_TIMERS,
    setupFiles: [
      "../../packages/shared/src/testing/longTempDir.ts",
      "../../packages/shared/src/testing/providerEnv.ts",
      "../../packages/shared/src/testing/gitEnv.ts",
    ],
  },
} satisfies TestProjectInlineConfiguration;

const browserPattern = "src/**/*.browser.test.{ts,tsx}";

function chromiumInstances() {
  // The workspace runner bypasses scripts/test-browser.mjs. Chromium retains
  // iframe resources until the context closes, including on Linux CI runners.
  // Bound each instance while retaining a single Vite transform cache.
  const args = HostProcess.Arguments.defaultValue();
  if (!process.env.VITEST) {
    return [{ browser: "chromium" as const }];
  }
  // The Windows launcher already splits the suite into short-lived processes.
  // Starting every provider before Vitest selects a shard retains one SIGTERM
  // listener and a browser context per batch, even for batches with no files.
  if (args.some((arg) => /^--shard=\d+\/(?:[2-9]|\d{2,})$/.test(arg))) {
    return [{ browser: "chromium" as const, maxWorkers: 2 }];
  }
  // Keep an explicit file batch in the same context. Otherwise even a small
  // selection can start every Playwright provider and its SIGTERM listener.
  const requested = new Set(
    args
      .filter((arg) => /\.browser\.test\.tsx?$/.test(arg))
      .map((arg) => arg.replaceAll("\\", "/").replace(/^(?:.*\/)?src\//, "src/")),
  );
  const files = NodeFS.globSync(browserPattern, { cwd: import.meta.dirname })
    .map((file) => file.replaceAll("\\", "/"))
    .sort()
    .sort((a, b) => Number(requested.has(b)) - Number(requested.has(a)));
  const size = 24;
  return Array.from({ length: Math.ceil(files.length / size) }, (_, index) => ({
    browser: "chromium" as const,
    name: `browser (chromium ${index + 1})`,
    include: files.slice(index * size, (index + 1) * size),
    maxWorkers: 2,
  }));
}

const browserTestProject = {
  extends: true,
  // Pre-bundle lazy browser and worker dependencies to avoid mid-run reloads.
  optimizeDeps: {
    include: [
      "vite-plus/test/browser",
      "@base-ui/react/autocomplete",
      "saxes",
      "@betteroffice/docx/editor",
      "@betteroffice/docx/layout",
      "@betteroffice/docx/layout/render",
      "@betteroffice/docx/yrs",
      "@betteroffice/fonts",
      "@betteroffice/pptx",
      "@betteroffice/xlsx",
      "@betteroffice/xlsx/headless",
      "fast-xml-parser",
      "entities",
      "dompurify",
      "heic-to/csp",
      "jszip",
      "pdfjs-dist",
      "sql.js",
      "tiff",
    ],
  },
  test: {
    name: "browser",
    include: [browserPattern],
    // Each isolated Chromium page builds a separate app graph. Do not overlap
    // those heaps with the Node compiler and protocol fixture processes.
    sequence: { groupOrder: 1 },
    hookTimeout: 15_000,
    testTimeout: 15_000,
    fakeTimers: SHARED_FAKE_TIMERS,
    setupFiles: ["./test/browserSetup.ts"],
    api: { host: "127.0.0.1", port: 0, strictPort: false },
    browser: {
      enabled: true,
      headless: true,
      provider: playwright({
        launchOptions: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH
          ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH }
          : {},
      }),
      instances: chromiumInstances(),
      screenshotFailures: false,
      commands: {
        // Playwright's mouse outlives each test, so whatever mounts under its last
        // position starts hovered. test/browserSetup.ts parks it off the page before each test.
        resetPointer: async ({ page }) => {
          await page.mouse.move(-1, -1);
        },
      },
    },
  },
} satisfies TestProjectInlineConfiguration;

// Vitest initializes all Playwright providers in a sequence group before it
// schedules files. Bound both the active providers and per-context frame count.
// Explicit project selection keeps its public name and the CLI's own sharding.
function browserProjects() {
  const instances = browserTestProject.test.browser.instances;
  const args = HostProcess.Arguments.defaultValue();
  // Windows retains iframe allocations until a Chromium context closes. Starting
  // two contexts together can exhaust commit before the next iframe connects.
  const batchSize = HostProcess.Platform.defaultValue() === "win32" ? 1 : 2;
  if (instances.length <= batchSize || args.some((arg) => /^--project(?:=|$)/.test(arg))) {
    return [browserTestProject];
  }
  return Array.from({ length: Math.ceil(instances.length / batchSize) }, (_, i) => ({
    ...browserTestProject,
    test: {
      ...browserTestProject.test,
      name: `browser batch ${i + 1}`,
      sequence: { groupOrder: i + 1 },
      browser: {
        ...browserTestProject.test.browser,
        instances: instances.slice(i * batchSize, (i + 1) * batchSize),
      },
    },
  }));
}

const browserBatches = browserProjects();

// A workspace test run also includes render scenarios. Keep its reports separate
// from the temporary directory supplied by scripts/render-metrics.ts.
const renderScenariosProject = {
  ...browserTestProject,
  test: {
    ...browserTestProject.test,
    name: "renders",
    sequence: { groupOrder: browserBatches.length + 1 },
    include: ["test/*.renders.tsx"],
    // App scenarios mount the whole app per test, which outlasts 15s on a loaded machine.
    hookTimeout: 60_000,
    testTimeout: 60_000,
    setupFiles: ["./test/renderCounter.ts", ...browserTestProject.test.setupFiles],
    browser: {
      ...browserTestProject.test.browser,
      // Vitest names each instance in place, so a shared array would clash with the browser project.
      instances: [{ browser: "chromium" }],
      commands: {
        ...browserTestProject.test.browser.commands,
        writeRenderReport: async (_context, scenario: string, json: string) => {
          const directory =
            process.env.COOP_CODE_RENDER_REPORT_DIR ??
            `${import.meta.dirname}/../../target/render-reports`;
          await NodeFS.promises.mkdir(directory, { recursive: true });
          await NodeFS.promises.writeFile(`${directory}/${scenario}.json`, json);
        },
      },
    },
  },
} satisfies TestProjectInlineConfiguration;

function resolveDevProxyTarget(
  backendPort: string | undefined,
  wsUrl: string | undefined,
): string | undefined {
  const port = Number(backendPort?.trim());
  if (Number.isInteger(port) && port > 0) {
    return `http://localhost:${port}/`;
  }

  // dev:desktop connects directly to the backend; derive its target from the explicit WebSocket URL.
  if (!wsUrl) {
    return undefined;
  }

  try {
    const url = new URL(wsUrl);
    if (url.protocol === "ws:") {
      url.protocol = "http:";
    } else if (url.protocol === "wss:") {
      url.protocol = "https:";
    }
    url.pathname = "";
    url.search = "";
    url.hash = "";
    return url.toString();
  } catch {
    return undefined;
  }
}

const devProxyTarget = resolveDevProxyTarget(process.env.COOP_CODE_PORT, configuredWsUrl);

// Brotli quality 5 encodes in hundreds of ms; default quality 11 would replace transfer stalls with encode stalls.
function devCompressionPlugin(): Plugin {
  return {
    name: "coop:dev-compression",
    apply: "serve",
    configureServer(server) {
      server.middlewares.use(
        compression({
          brotli: { params: { [NodeZlib.constants.BROTLI_PARAM_QUALITY]: 5 } },
        }) as unknown as Connect.NextHandleFunction,
      );
    },
  };
}

// A static import cycle between chunks can run a chunk before the values it imports exist,
// which blanks the app at boot. Fail the build instead of shipping it.
function chunkCycleGuardPlugin(): Plugin {
  return {
    name: "coop:chunk-cycle-guard",
    apply: "build",
    generateBundle(_options, bundle) {
      const done = new Set<string>();
      const visit = (fileName: string, path: string[]) => {
        if (done.has(fileName)) return;
        const start = path.indexOf(fileName);
        if (start !== -1) {
          this.error(`Chunk import cycle: ${[...path.slice(start), fileName].join(" -> ")}`);
        }
        const chunk = bundle[fileName];
        if (chunk?.type !== "chunk") return;
        for (const imported of chunk.imports) visit(imported, [...path, fileName]);
        done.add(fileName);
      };
      for (const fileName of Object.keys(bundle)) visit(fileName, []);
    },
  };
}

// Bundled dev never evicts emitted files from memory (vitejs/vite#23781), so hashed names keep
// a copy of every changed chunk from every rebuild. Fixed names overwrite the previous copy.
function bundledDevStableNamesPlugin(): Plugin {
  return {
    name: "coop:bundled-dev-stable-names",
    apply: "serve",
    outputOptions: (options) => ({
      ...options,
      chunkFileNames: "assets/[name].js",
      assetFileNames: "assets/[name][extname]",
    }),
  };
}

// Stamps index.html's title with the name branding.ts resolves once the app
// loads, so a tab opens on the right channel instead of flashing another's.
// Desktop swaps in its injected branding from an inline script in index.html.
function bootstrapTitlePlugin(): Plugin {
  let development = false;
  return {
    name: "coop:bootstrap-title",
    configResolved(config) {
      // The same flag Vite exposes to the app as import.meta.env.DEV.
      development = !config.isProduction;
    },
    transformIndexHtml(html) {
      const stageLabel = resolveWebAppStageLabel({
        hostedAppChannel: configuredHostedAppChannel,
        development,
      });
      const title = formatAppDisplayName({ baseName: "Co-op Code", stageLabel });
      return html.replace(/<title>[^<]*<\/title>/, `<title>${title}</title>`);
    },
  };
}

// Router-core needs a base for URL arithmetic even in an opaque-origin
// WebView. Its default would resolve relative links to a real local service.
function routerOriginPlugin(): Plugin {
  return {
    name: "coop:router-origin",
    apply: "build",
    transform(code, id) {
      if (!id.replaceAll("\\", "/").endsWith("/@tanstack/router-core/dist/esm/router.js")) {
        return;
      }
      // Both literals have the same width. Every original line and column
      // stays in place, so preserve the upstream source map.
      return {
        code: code.replace('this.origin = "http://localhost"', 'this.origin = "http://r.invalid"'),
        map: null,
      };
    },
    generateBundle(_, bundle) {
      for (const asset of Object.values(bundle)) {
        if (asset.type === "chunk" && /(?:https?|wss?):\/\/localhost\b/i.test(asset.code)) {
          this.error(`Hard-coded localhost URL in ${asset.fileName}`);
        }
      }
    },
  };
}

// Allow Tailnet hosts for sharing; Tailscale-controlled DNS prevents attacker rebinding.
const configuredAllowedHosts = (process.env.COOP_CODE_DEV_ALLOWED_HOSTS ?? "")
  .split(",")
  .map((entry) => entry.trim())
  .filter((entry) => entry.length > 0);
const allowedHosts = [".ts.net", ...configuredAllowedHosts];

export default defineConfig(({ command }) => {
  const buildSourcemap = resolveBuildSourcemap(process.env.COOP_CODE_WEB_SOURCEMAP);
  // `vp dev` and `--built` dev pair this client with a server run from source, which reports the
  // manifest version. Only a production build is paired with a packed server.
  const configuredAppVersion =
    process.env.APP_VERSION?.trim() ||
    (command === "build" && !builtDev
      ? resolveTaggedSourceVersion(`${import.meta.dirname}/../..`, pkg.version)
      : pkg.version);
  return {
    run: {
      tasks: {
        // A local tsbuildinfo is leftover build state, not a typecheck input.
        typecheck: {
          command: "effect-tsgo tsrs --noEmit",
          cache: { input: [{ auto: true }, "!*.tsbuildinfo"] },
        },
      },
    },
    assetsInclude: ["**/*.wasm"],
    plugins: [
      bootstrapTitlePlugin(),
      routerOriginPlugin(),
      shikiAssetsPlugin(),
      devCompressionPlugin(),
      chunkCycleGuardPlugin(),
      builtDev
        ? undefined
        : thirdPartyLicensesPlugin({
            bundleName: "web",
            configFile: new URL("../../third-party-licenses.config.json", import.meta.url),
            packageManifests: [{ bundle: "web", path: new URL("./package.json", import.meta.url) }],
          }),
      tanstackRouter({ autoCodeSplitting: true }),
      react({ compiler: true }),
      tailwindPlugins(bundledDev),
      warmBundledDevPlugin(),
      bundledDev ? bundledDevStableNamesPlugin() : undefined,
    ],
    optimizeDeps: {
      include: [
        "@pierre/diffs",
        "@pierre/diffs/edit",
        "@pierre/diffs/react",
        "@pierre/diffs/worker/worker.js",
        "effect/Array",
        "effect/Order",
        "react-dom/client",
      ],
    },
    define: {
      "import.meta.env.VITE_WS_URL": JSON.stringify(configuredWsUrl ?? ""),
      // Override .env URLs with empty values in single-origin dev so clients use window.location.origin.
      "import.meta.env.VITE_HTTP_URL": JSON.stringify(configuredHttpUrl ?? ""),
      "import.meta.env.VITE_HOSTED_APP_URL": JSON.stringify(configuredHostedAppUrl ?? ""),
      "import.meta.env.VITE_HOSTED_APP_CHANNEL": JSON.stringify(configuredHostedAppChannel),
      "import.meta.env.COOP_CODE_DESKTOP_UPDATE_REPOSITORY": JSON.stringify(
        configuredDesktopUpdateRepository,
      ),
      "import.meta.env.COOP_CODE_FEATURE_SECRETS": JSON.stringify(configuredFeatureSecrets),
      "import.meta.env.VITE_RELEASE_CHANNEL": JSON.stringify(configuredReleaseChannel),
      "import.meta.env.APP_VERSION": JSON.stringify(configuredAppVersion),
    },
    resolve: {
      tsconfigPaths: true,
      dedupe: ["react", "react-dom"],
    },
    experimental: {
      bundledDev,
    },
    server: {
      host,
      port,
      strictPort: true,
      allowedHosts,
      // Warm the module graph before first request to avoid serial import transforms over tailnet.
      // Bundled dev ignores this; warmBundledDevPlugin handles it there.
      warmup: {
        clientFiles: ["./src/main.tsx"],
      },
      watch: { exclude: rolldownWatchExclude },
      ...(devProxyTarget
        ? {
            // Share prefixes with the backend catch-all so the proxy and 404 lists cannot drift.
            proxy: Object.fromEntries(
              DEV_PROXIED_PATH_PREFIXES.map((prefix) => [
                prefix,
                {
                  target: devProxyTarget,
                  changeOrigin: !DEV_PROXIED_ORIGIN_PRESERVING_PREFIXES.has(prefix),
                  ...(prefix === "/ws" || prefix === "/api" ? { ws: true } : {}),
                },
              ]),
            ),
          }
        : {}),
      // Electron needs an explicit HMR host; elsewhere derive it from page origin for Tailscale/LAN.
      ...(explicitHost
        ? {
            hmr: {
              protocol: "ws",
              host: explicitHost,
              clientPort: port,
            },
          }
        : {}),
    },
    // Tailwind needs devSourcemap to avoid Rolldown SOURCEMAP_BROKEN on sourcemapped builds.
    css: {
      devSourcemap: buildSourcemap !== false,
    },
    build: {
      outDir: "dist",
      emptyOutDir: true,
      manifest: true,
      sourcemap: buildSourcemap,
      ...(builtDev ? { watch: { exclude: rolldownWatchExclude } } : {}),
      rolldownOptions: {
        output: {
          codeSplitting: {
            includeDependenciesRecursively: true,
            minSize: 65_536,
            // Coalesce tiny icon chunks without moving application modules across route boundaries.
            groups: WEB_CODE_SPLITTING_GROUPS.map((group) =>
              group.name.startsWith("vendor-lucide-")
                ? { ...group, entriesAwareMergeThreshold: 8_192 }
                : group,
            ),
          },
          // PDF.js resolves decoder modules and ICC data relative to wasmUrl.
          assetFileNames: (asset) =>
            asset.originalFileNames.some((path) => /[/\\]pdfjs-dist[/\\]wasm[/\\]/.test(path))
              ? `assets/pdfjs-${pdfjsPkg.version}/[name][extname]`
              : "assets/[name]-[hash][extname]",
        },
      },
    },
    worker: {
      plugins: () => [chunkCycleGuardPlugin(), shikiAssetsPlugin()],
      rolldownOptions: {
        output: { codeSplitting: { groups: [CPP_MACRO_GROUP] } },
      },
      format: "es",
    },
    test: {
      projects: [
        defineProject(unitTestProject),
        ...browserBatches.map((project) => defineProject(project)),
        defineProject(renderScenariosProject),
      ],
    },
  };
});
