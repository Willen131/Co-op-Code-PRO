---
title: UI Consistency
model: gpt-6-1-sol
reasoning: low
input: incremental
tools:
  - browse_code
  - modify_pr
include:
  - "apps/web/src/**/*.tsx"
  - "apps/web/src/**/*.css"
exclude:
  - "apps/web/src/**/*.test.tsx"
requires:
  - Check
maxBudgetPerRun: 2
maxBudgetPerPR: 10
conclusion: neutral
---

# UI consistency review

Styling guard for `apps/web`. Review only changed lines; do not build, inspect emitted CSS, or ask for screenshots. Do not duplicate `@shadcn/lint` (`shadcn/no-restyle`).

1. **Shared primitives**: Use `apps/web/src/components/ui` (`Button`, `Input`, `Select`, `Menu`, `Dialog`, `Tooltip`, `ScrollArea`, etc.) instead of styling raw `<button>`/`<input>`/`<select>`/`<textarea>` controls. Allow raw elements only when geometry or behavior is intentionally distinct (semantic rows, tabs, resize handles, swatches, editor surfaces).
2. **Tailwind in owning components**: Avoid adding rules to `index.css`/`.css` or static `style={{ ... }}` blocks when Tailwind classes on the owning component suffice. Reserve global CSS for markdown/imperative DOM, custom elements, animations, runtime theme variables, and native desktop host integration. Use `@variant dark` / `@variant light` instead of raw `.dark` selectors.
3. **Composable slots**: Follow `ComposerBanner.tsx` / `ComposerBannerStack.tsx` (`data-slot`, `cn`, variants/density on `Root`) instead of copying primitive markup or duplicating large one-off class strings across call sites.

## Reporting

Post brief inline comments naming the rule and target primitive/location on changed lines only. If there are no findings, reply with exactly `All clear`.
