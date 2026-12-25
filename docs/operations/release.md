# Building Co-op Code for distribution

## Windows

Use Node.js 26.13.1 and pnpm 12.14.0 from the repository root. Install dependencies from the checked-in lockfile:

```powershell
pnpm install --frozen-lockfile
```

For local testing, run `pnpm run build:desktop`, followed by `pnpm run start:desktop`. These commands use Electron from the checkout.

To create an x64 NSIS installer locally:

```powershell
pnpm run dist:desktop:win:x64 --output-dir release
```

For Windows on ARM, use `dist:desktop:win:arm64`. On the build machine, Electron and the packaging tools must be available. Distribute the generated installer from the output directory. Agent CLIs are installed and authenticated separately on the recipient's computer.

Desktop packaging runs electron-builder with `--publish never`. Signing is opt-in with `--signed` and requires the distributor's own signing credentials. Installing a newer version with the same application identity and data directory retains the local profile.

## Other platforms

Run `pnpm run dist:desktop:dmg:arm64` or `pnpm run dist:desktop:dmg:x64` on macOS. Run `pnpm run dist:desktop:linux` on Linux. Pass `--output-dir release` to choose the output directory. The Arch packaging recipes take locally built AppImages as input.

## CLI archives

The standalone CLI installer scripts accept a release base URL and version. Supply archives and their SHA256SUMS on your own release host. The Electron application can be built and started independently of any CLI release host.
