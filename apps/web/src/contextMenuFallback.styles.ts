const SVG_NS = "http://www.w3.org/2000/svg";

export const MENU_SURFACE_CLASS = "animate-popover-in";

export const MENU_SURFACE_CSS =
  "position:fixed;inset:auto;margin:0;padding:0;z-index:10000;min-width:11rem;max-width:24rem;overflow:hidden;border-radius:10px;background:var(--bg-popover);border:1px solid var(--border-strong);box-shadow:var(--od-shadow-modal);background-clip:padding-box;color:var(--contrast-popover-foreground,var(--popover-foreground));outline:none;pointer-events:auto;transform-origin:top left;-webkit-app-region:no-drag;";

export const MENU_LIST_CSS =
  "display:flex;flex-direction:column;gap:2px;max-height:calc(100vh - 0.5rem);min-width:0;max-width:24rem;overflow-x:hidden;overflow-y:auto;padding:4px;";

export const MENU_SEPARATOR_CSS =
  "height:1px;margin:4px 8px;background:var(--border-hairline);flex-shrink:0;";

export const MENU_HEADER_CSS =
  "padding:6px 12px 4px;font-family:var(--font-sans,system-ui,sans-serif);font-size:0.75rem;font-weight:500;line-height:1rem;color:var(--contrast-muted-foreground,var(--muted-foreground));user-select:none;";

export const MENU_ITEM_CSS =
  "display:flex;width:100%;min-height:34px;align-items:center;gap:8px;border:0;border-radius:6px;background:transparent;padding:6px 12px;color:var(--contrast-foreground,var(--foreground));font-family:var(--font-sans,system-ui,sans-serif);font-size:0.8125rem;font-weight:400;line-height:1.25rem;text-align:left;cursor:default;user-select:none;outline:none;transition:background-color 90ms ease,color 90ms ease;";

export const MENU_LABEL_CSS =
  "min-width:0;flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;";

export const MENU_DETAIL_CSS =
  "margin-inline-start:auto;flex-shrink:0;padding-inline-start:1rem;color:var(--contrast-muted-foreground,var(--muted-foreground));font-size:0.75rem;line-height:1rem;";

function createSvgIcon(
  ownerDocument: Document,
  pathD: string,
  cssText: string,
  dataKey: "contextMenuCheck" | "contextMenuChevron",
): SVGSVGElement | null {
  if (typeof ownerDocument.createElementNS !== "function") {
    return null;
  }
  const svg = ownerDocument.createElementNS(SVG_NS, "svg");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("xmlns", SVG_NS);
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.style.cssText = cssText;
  svg.dataset[dataKey] = "true";

  const path = ownerDocument.createElementNS(SVG_NS, "path");
  path.setAttribute("d", pathD);
  svg.appendChild(path);
  return svg;
}

export function createCheckIcon(ownerDocument: Document = document): SVGSVGElement | null {
  return createSvgIcon(
    ownerDocument,
    "M20 6 9 17l-5-5",
    "width:14px;height:14px;flex-shrink:0;color:currentColor;",
    "contextMenuCheck",
  );
}

export function createSubmenuChevronIcon(ownerDocument: Document = document): SVGSVGElement | null {
  return createSvgIcon(
    ownerDocument,
    "m9 18 6-6-6-6",
    "width:14px;height:14px;margin-inline-start:auto;flex-shrink:0;color:var(--contrast-muted-foreground,var(--muted-foreground));opacity:0.78;",
    "contextMenuChevron",
  );
}

export function createCheckSpacer(ownerDocument: Document = document): HTMLSpanElement {
  const spacer = ownerDocument.createElement("span");
  spacer.style.cssText = "display:inline-block;width:14px;height:14px;flex-shrink:0;";
  spacer.dataset.contextMenuCheckSpacer = "true";
  spacer.setAttribute("aria-hidden", "true");
  return spacer;
}

export function applyMenuItemState(
  button: HTMLButtonElement,
  state: {
    readonly destructive: boolean;
    readonly disabled: boolean;
    readonly highlighted: boolean;
  },
): void {
  if (state.disabled) {
    button.style.background = "transparent";
    button.style.color = "var(--contrast-muted-foreground,var(--muted-foreground))";
    button.style.opacity = "0.56";
    button.style.pointerEvents = "none";
    return;
  }
  if (state.destructive) {
    button.style.background = state.highlighted
      ? "color-mix(in srgb, var(--destructive) 14%, transparent)"
      : "transparent";
    button.style.color = "var(--destructive-foreground)";
    return;
  }
  button.style.background = state.highlighted ? "var(--bg-track-hover)" : "transparent";
  button.style.color = state.highlighted
    ? "var(--contrast-accent-foreground,var(--accent-foreground))"
    : "var(--contrast-foreground,var(--foreground))";
}
