import type { ReactNode } from "react";

import { cn } from "~/lib/utils";
import { TELEMETRY_CSS_VAR, type TelemetryStatusTone } from "./telemetryTokens";

export interface RingGaugeProps {
  readonly value: number | null;
  readonly variant: "full" | "semi";
  readonly tone: TelemetryStatusTone;
  readonly size?: number | undefined;
  readonly strokeWidth?: number | undefined;
  readonly centerLabel?: ReactNode | undefined;
  readonly centerSublabel?: ReactNode | undefined;
  readonly ariaLabel: string;
  readonly className?: string | undefined;
}

function clampPercent(value: number | null): number | null {
  if (value === null || !Number.isFinite(value)) return null;
  return Math.min(100, Math.max(0, value));
}

export function RingGauge({
  value,
  variant,
  tone,
  size,
  strokeWidth,
  centerLabel,
  centerSublabel,
  ariaLabel,
  className,
}: RingGaugeProps) {
  const resolvedSize = size ?? (variant === "semi" ? 148 : 28);
  const resolvedStroke = strokeWidth ?? (variant === "semi" ? 10 : 3);
  const clamped = clampPercent(value);
  const strokeColor = TELEMETRY_CSS_VAR[tone];
  const radius = Math.max(1, (resolvedSize - resolvedStroke) / 2);
  const center = resolvedSize / 2;
  const hasCenterContent = centerLabel !== undefined || centerSublabel !== undefined;

  if (variant === "semi") {
    const svgHeight = radius + resolvedStroke;
    const arcLength = Math.PI * radius;
    const dashOffset = clamped !== null ? arcLength * (1 - clamped / 100) : arcLength;
    const arcPath = `M ${center - radius} ${center} A ${radius} ${radius} 0 0 1 ${center + radius} ${center}`;

    return (
      <div
        data-slot="telemetry-ring-gauge"
        className={cn("relative inline-flex shrink-0 flex-col items-center justify-end", className)}
        style={{ width: resolvedSize, height: svgHeight }}
      >
        <svg
          role="img"
          aria-label={ariaLabel}
          width={resolvedSize}
          height={svgHeight}
          viewBox={`0 0 ${resolvedSize} ${svgHeight}`}
          className="block overflow-visible"
        >
          <path
            d={arcPath}
            fill="none"
            stroke="var(--telemetry-track)"
            strokeWidth={resolvedStroke}
            strokeLinecap="round"
          />
          {clamped !== null && clamped > 0 ? (
            <path
              d={arcPath}
              fill="none"
              stroke={strokeColor}
              strokeWidth={resolvedStroke}
              strokeLinecap="round"
              strokeDasharray={arcLength}
              strokeDashoffset={dashOffset}
              className="transition-all duration-200 motion-reduce:transition-none"
            />
          ) : null}
        </svg>
        {hasCenterContent ? (
          <div className="pointer-events-none absolute inset-x-0 bottom-0 flex flex-col items-center justify-end text-center leading-tight">
            {centerLabel !== undefined ? <div>{centerLabel}</div> : null}
            {centerSublabel !== undefined ? <div>{centerSublabel}</div> : null}
          </div>
        ) : null}
      </div>
    );
  }

  const circumference = 2 * Math.PI * radius;
  const dashOffset = clamped !== null ? circumference * (1 - clamped / 100) : circumference;

  return (
    <div
      data-slot="telemetry-ring-gauge"
      className={cn("relative inline-flex shrink-0 items-center justify-center", className)}
      style={{ width: resolvedSize, height: resolvedSize }}
    >
      <svg
        role="img"
        aria-label={ariaLabel}
        width={resolvedSize}
        height={resolvedSize}
        viewBox={`0 0 ${resolvedSize} ${resolvedSize}`}
        className="block -rotate-90 overflow-visible"
      >
        <circle
          cx={center}
          cy={center}
          r={radius}
          fill="none"
          stroke="var(--telemetry-track)"
          strokeWidth={resolvedStroke}
        />
        {clamped !== null && clamped > 0 ? (
          <circle
            cx={center}
            cy={center}
            r={radius}
            fill="none"
            stroke={strokeColor}
            strokeWidth={resolvedStroke}
            strokeLinecap="round"
            strokeDasharray={circumference}
            strokeDashoffset={dashOffset}
            className="transition-all duration-200 motion-reduce:transition-none"
          />
        ) : null}
      </svg>
      {hasCenterContent ? (
        <div className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center text-center leading-none">
          {centerLabel !== undefined ? <div>{centerLabel}</div> : null}
          {centerSublabel !== undefined ? <div>{centerSublabel}</div> : null}
        </div>
      ) : null}
    </div>
  );
}
