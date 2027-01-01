# Brand icons

[coop-code-19pct.svg](prod/coop-code-19pct.svg) is the master artwork for all channels.
The dark plate has a 19% corner radius. Preserve the transparent canvas outside it.
The web components import this SVG directly. Keep `prod/logo.svg` and the three
Icon Composer image layers in sync with it. The Composer background is transparent.

## Raster assets

Use an SVG rasterizer with alpha-aware supersampling. The current renders use Skia
at 16x through 128 px, 8x through 512 px, and 4x at 1024 px. Average premultiplied
RGBA samples and keep the four corner pixels fully transparent, including at 16 px.

- Follow [brand-assets.ts](../scripts/lib/brand-assets.ts) for development, nightly,
  production, and the public web copies. Export 16, 32, 180, 192, 512 and 1024 px PNGs.
- Use `WINDOWS_ICON_SIZES` and `encodePngIco` from [icon-export.ts](../scripts/lib/icon-export.ts)
  for all Windows icons and favicons. Copy the production ICO to
  [coop-desktop.ico](../core/bins/coop-desktop/resources/coop-desktop.ico) for resource 101.
- Package the same PNGs in `prod/co-op-code.icns` with the standard and Retina sizes.
- Run `scripts/generate-installer-art.py` to refresh the NSIS header and sidebar.
  NSIS uses the production Windows ICO for the installer and uninstaller.

The legacy Icon Composer exporter requires macOS and applies platform-specific
rendering. Use the SVG directly for the shared 19% artwork on Windows.
