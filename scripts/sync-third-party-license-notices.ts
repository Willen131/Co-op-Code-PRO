// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - This is a build-time filesystem script.

import * as NodePath from "node:path";

import {
  generateThirdPartyLicenseManifest,
  syncThirdPartyLicenseNotices,
} from "./lib/third-party-licenses.ts";

const configFile = NodePath.resolve("third-party-licenses.config.json");

await syncThirdPartyLicenseNotices(configFile);

// Verify that all web + native Rust/C++20 custom notices resolve cleanly against local templates.
const manifest = await generateThirdPartyLicenseManifest({
  configFile,
  bundleName: "web",
  packageManifests: [{ bundle: "web", path: NodePath.resolve("apps/web/package.json") }],
});
console.log(
  `Verified ${String(manifest.entries.length)} third-party license entries from ${NodePath.basename(configFile)}.`,
);
