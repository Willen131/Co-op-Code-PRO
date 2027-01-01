import { cn } from "~/lib/utils";
import { TELEMETRY_BG_CLASS, type TelemetryColorToken } from "./telemetryTokens";

export interface TelemetryStackedSegment {
  readonly id: string;
  readonly percent: number;
  readonly colorToken: TelemetryColorToken;
  readonly inlineText?: string | undefined;
  readonly ariaSegmentLabel?: string | undefined;
}

export interface StackedBarProps {
  readonly segments: readonly TelemetryStackedSegment[];
  readonly variant: "labeled" | "thin";
  readonly ariaLabel: string;
  readonly className?: string | undefined;
}

export function StackedBar({ segments, variant, ariaLabel, className }: StackedBarProps) {
  const visibleSegments = segments.filter(
    (segment) => Number.isFinite(segment.percent) && segment.percent > 0,
  );

  return (
    <div
      data-slot="telemetry-stacked-bar"
      role="group"
      aria-label={ariaLabel}
      className={cn(
        "flex w-full gap-0.5 overflow-hidden rounded-full bg-telemetry-track",
        variant === "labeled" ? "h-3.5" : "h-1.5",
        className,
      )}
    >
      {visibleSegments.map((segment) => {
        const clampedPercent = Math.min(100, segment.percent);
        const showInlineText =
          variant === "labeled" && segment.percent >= 8 && Boolean(segment.inlineText);

        return (
          <div
            key={segment.id}
            aria-label={segment.ariaSegmentLabel}
            className={cn(
              "flex h-full min-w-0 items-center justify-center overflow-hidden first:rounded-l-full last:rounded-r-full transition-all duration-200 motion-reduce:transition-none",
              TELEMETRY_BG_CLASS[segment.colorToken],
            )}
            style={{ width: `${clampedPercent}%` }}
          >
            {showInlineText ? (
              <span className="truncate px-1 text-3xs font-semibold leading-none tabular-nums text-telemetry-on-bar">
                {segment.inlineText}
              </span>
            ) : null}
          </div>
        );
      })}
    </div>
  );
}
