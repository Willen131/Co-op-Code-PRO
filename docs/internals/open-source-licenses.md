# Open source license notices

> This page includes details of the earlier implementation. For v0.2.0, see the
> [distribution notices](../../THIRD-PARTY-NOTICES.txt).

License notices are generated independently for the client that ships them:

- The web build emits `third-party-licenses.json` beside `index.html`. The Settings page loads that
  static file, so the same artifact works in hosted web, the client bundled with `npx coop-code`, and
  desktop.

## What the build collects

The generator follows installed production and optional dependencies, including dependencies of
workspace packages, and omits first-party `@coop-code/*` packages. The web manifest starts from the
web, server, and desktop package manifests.

The build fails when a collected package has no distributable license identifier or contains no
license or notice text. Generated notices use license templates from the pinned SPDX License List,
committed under `third-party-licenses/spdx/`. Builds never fetch them, so a network blip cannot
fail a build. A build fails when a configured template is missing; run `vp run licenses:sync` to
download it, then commit the new file.

## Custom notices and package overrides

The repository-level `third-party-licenses.config.json` holds manually maintained exceptions for
all clients. Add an entry to `customNotices` for adapted icons, fonts, media, native modules, or
another asset that did not come from an npm package:

```json
{
  "name": "asset-name",
  "license": "CC-BY-4.0",
  "generatedNotices": [
    {
      "licenseId": "CC-BY-4.0",
      "preamble": ["Asset by Example Author. Changes: converted to MP3."]
    }
  ],
  "sourceUrl": "https://example.com/source",
  "bundles": ["assets", "web"]
}
```

Each `generatedNotices` item names an SPDX license template and can add `copyrights` or a short
`preamble` for attribution and provenance. Multiple items are joined into one row for software
that vendors separately licensed code. Keep `noticeFile` or `noticeFiles` only when a vendored
source tree already carries an intrinsic license file that should remain beside it. Paths are
relative to the config file. `bundles` controls which generated manifests include the entry and
supplies the label shown to users. Use `includeInBundles` when those differ, such as an optional
server tool that should appear in both client manifests but is not bundled into either client.

The `agent-device` and `expo-device-hub` custom notices take their versions from the
installer pins. Keep their package names
in the config; their versions do not need manual updates.

Use `packageOverrides` only when an installed npm archive omits its notice or has incorrect
metadata:

```json
{
  "name": "package-name",
  "version": "1.2.3",
  "generatedNotice": {
    "licenseId": "MIT",
    "copyrights": ["Copyright (c) 2026 Example Author"]
  },
  "license": "MIT",
  "sourceUrl": "https://example.com/package-name"
}
```

For packages containing separately licensed code, use `generatedNotices` with an array of templates instead of `generatedNotice`. The generator includes every notice in the package row.

`version`, `license`, and `sourceUrl` are optional. Omitting `version` applies the override to every
installed version of that package. An override can use `repositoryUrl` instead of `name` when
several packages from one monorepo share the same notice:

```json
{
  "repositoryUrl": "https://github.com/example/project",
  "generatedNotice": {
    "licenseId": "Apache-2.0"
  }
}
```

The generator also reuses an installed sibling package's notice when both packages declare the
same normalized repository and license. A name-and-version override always wins over these
repository fallbacks.

The `@react-grab/cli` override uses the root React Grab repository's MIT license because the CLI's
npm archive omits both its license field and license file. Keep the override until the published
CLI package carries that metadata itself.
