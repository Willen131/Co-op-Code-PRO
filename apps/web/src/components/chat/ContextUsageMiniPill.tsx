import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

export const CONTEXT_USAGE_COLOR_NORMAL = "var(--emerald-accent)";
export const CONTEXT_USAGE_COLOR_WARNING = "var(--warning)";
export const CONTEXT_USAGE_COLOR_CRITICAL = "var(--error)";

export type ContextUsageTone = "normal" | "warning" | "critical";

export interface ContextUsagePillModel {
  readonly hasRatio: boolean;
  readonly ratio: number;
  readonly percent: number;
  readonly label: string;
  readonly tone: ContextUsageTone;
  readonly fillColor: string;
  readonly fillWidthCss: string;
  readonly fillMinWidthPx: number;
  readonly defaultTooltip: string;
}

export interface ContextUsageMiniPillProps {
  readonly usedTokens: number | null | undefined;
  readonly maxTokens: number | null | undefined;
  readonly tooltipLabel?: string | undefined;
}

function formatCompactTokenCount(value: number): string {
  const safe = Math.max(0, value);
  if (safe >= 1e6) {
    return `${(safe / 1e6).toFixed(1)}M`;
  }
  if (safe >= 1e3) {
    return `${(safe / 1e3).toFixed(1).replace(/\.0$/, "")}k`;
  }
  return String(Math.round(safe));
}

export function computeContextUsagePill(
  usedTokens: number | null | undefined,
  maxTokens: number | null | undefined,
): ContextUsagePillModel {
  const hasUsed = typeof usedTokens === "number" && Number.isFinite(usedTokens) && usedTokens >= 0;
  const hasMax = typeof maxTokens === "number" && Number.isFinite(maxTokens) && maxTokens > 0;
  const safeUsed = hasUsed ? usedTokens : null;

  if (!hasMax || safeUsed === null) {
    const fallbackLabel = safeUsed !== null ? formatCompactTokenCount(safeUsed) : "–";
    return {
      hasRatio: false,
      ratio: 0,
      percent: 0,
      label: fallbackLabel,
      tone: "normal",
      fillColor: CONTEXT_USAGE_COLOR_NORMAL,
      fillWidthCss: "0%",
      fillMinWidthPx: 0,
      defaultTooltip: fallbackLabel,
    };
  }

  const ratio = Math.min(1, Math.max(0, safeUsed / maxTokens));
  const percent = Math.min(100, Math.round((100 * safeUsed) / maxTokens));
  const tone: ContextUsageTone = ratio >= 0.85 ? "critical" : ratio >= 0.65 ? "warning" : "normal";
  const fillColor =
    tone === "critical"
      ? CONTEXT_USAGE_COLOR_CRITICAL
      : tone === "warning"
        ? CONTEXT_USAGE_COLOR_WARNING
        : CONTEXT_USAGE_COLOR_NORMAL;
  const hasFill = safeUsed > 0;

  return {
    hasRatio: true,
    ratio,
    percent,
    label: `${percent}%`,
    tone,
    fillColor,
    fillWidthCss: hasFill ? `${(ratio * 100).toFixed(1)}%` : "0%",
    fillMinWidthPx: hasFill ? 8 : 0,
    defaultTooltip: `${formatCompactTokenCount(safeUsed)} / ${formatCompactTokenCount(maxTokens)} (${(ratio * 100).toFixed(1)}%)`,
  };
}

export function ContextUsageMiniPill({
  usedTokens,
  maxTokens,
  tooltipLabel,
}: ContextUsageMiniPillProps) {
  const model = computeContextUsagePill(usedTokens, maxTokens);

  return (
    <Tooltip>
      <TooltipTrigger render={<span className="inline-flex shrink-0 items-center gap-2" />}>
        <span className="text-xs tabular-nums text-text-muted">{model.label}</span>
        {model.hasRatio ? (
          <span
            aria-hidden="true"
            className="flex h-[11px] w-[30px] items-center overflow-hidden rounded-full bg-track p-0.5"
          >
            {model.fillMinWidthPx > 0 ? (
              <span
                className="h-[7px] rounded-full transition-[width,background-color] duration-150"
                style={{
                  width: model.fillWidthCss,
                  minWidth: `${model.fillMinWidthPx}px`,
                  backgroundColor: model.fillColor,
                }}
              />
            ) : null}
          </span>
        ) : null}
      </TooltipTrigger>
      <TooltipPopup side="top">{tooltipLabel ?? model.defaultTooltip}</TooltipPopup>
    </Tooltip>
  );
}
