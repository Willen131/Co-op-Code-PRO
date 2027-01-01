import type { CSSProperties } from "react";

export const PIERRE_TREE_UNSAFE_CSS = `
  :host {
    --trees-bg-override: transparent;
    --trees-selected-bg-override: var(--accent);
    --trees-selected-fg-override: var(--accent-foreground);
    --trees-bg-muted-override: color-mix(in srgb, var(--accent) 50%, transparent);
    --trees-indent-guide-bg-override: var(--border);
    --trees-level-gap-override: 6px;
    --trees-focus-ring-color-override: var(--ring);
    --trees-selected-focused-border-color-override: var(--ring);
    --trees-focus-ring-width-override: 2px;
    --trees-focus-ring-offset-override: -2px;
    --trees-border-color-override: color-mix(in srgb, currentColor 14%, transparent);
    --trees-font-family-override: var(--font-sans);
    --trees-font-size-override: 0.75rem;
  }
  [data-truncate-content='visible'] { overflow: hidden; text-overflow: ellipsis; }
  [data-truncate-marker] { display: none; }
  button[data-type='item'], button[data-type='item']::before { border-radius: var(--radius-md); }
  [data-item-section='spacing-item'] { opacity: 0.65; }
  button[data-item-selected='true'] { box-shadow: inset 2px 0 var(--ring); }
  button[data-type='item']:enabled:active { background-color: var(--accent); }
  svg[data-icon-name='coop-tree-icon-loading'] { opacity: 0.6; }
  @media (prefers-reduced-motion: no-preference) {
    svg[data-icon-name='coop-tree-icon-loading'] {
      animation: coop-tree-spin 1s linear infinite;
      animation-play-state: var(--visible-animation-state, paused);
    }
  }
  @keyframes coop-tree-spin { to { transform: rotate(360deg); } }
`;

export function pierreTreeStyle(colorScheme: "light" | "dark"): CSSProperties {
  return {
    colorScheme,
    ["--trees-fg-override" as string]: "var(--contrast-foreground)",
    ["--trees-fg-muted-override" as string]: "var(--contrast-muted-foreground)",
    ["--trees-status-ignored-override" as string]: "var(--contrast-muted-foreground)",
  };
}
