import { cn } from "~/lib/utils";
import { TELEMETRY_CSS_VAR, type TelemetryColorToken } from "./telemetryTokens";

export interface SparklineProps {
  readonly points: readonly (number | null)[];
  readonly width?: number | undefined;
  readonly height?: number | undefined;
  readonly colorToken?: TelemetryColorToken | undefined;
  readonly highlightLast?: boolean | undefined;
  readonly ariaLabel: string;
  readonly className?: string | undefined;
}

interface PlotPoint {
  readonly index: number;
  readonly x: number;
  readonly y: number;
}

export function Sparkline({
  points,
  width = 56,
  height = 20,
  colorToken = "blue",
  highlightLast = true,
  ariaLabel,
  className,
}: SparklineProps) {
  const padX = 2.5;
  const padY = 2.5;
  const plotW = Math.max(1, width - padX * 2);
  const plotH = Math.max(1, height - padY * 2);
  const strokeColor = TELEMETRY_CSS_VAR[colorToken];

  const validValues: number[] = [];
  for (const point of points) {
    if (point !== null && Number.isFinite(point)) {
      validValues.push(point);
    }
  }

  if (validValues.length < 2) {
    const midY = height / 2;
    return (
      <svg
        data-slot="telemetry-sparkline"
        role="img"
        aria-label={ariaLabel}
        width={width}
        height={height}
        viewBox={`0 0 ${width} ${height}`}
        className={cn("block shrink-0 overflow-visible", className)}
      >
        <line
          x1={padX}
          y1={midY}
          x2={width - padX}
          y2={midY}
          stroke="var(--telemetry-track)"
          strokeWidth={1.25}
          strokeDasharray="2 2"
          strokeLinecap="round"
        />
      </svg>
    );
  }

  const minVal = Math.min(...validValues);
  const maxVal = Math.max(...validValues);
  const span = maxVal - minVal;
  const denom = Math.max(1, points.length - 1);

  const runs: PlotPoint[][] = [];
  let currentRun: PlotPoint[] = [];
  let lastValid: PlotPoint | null = null;

  for (let i = 0; i < points.length; i += 1) {
    const value = points[i];
    if (value !== null && value !== undefined && Number.isFinite(value)) {
      const plotPoint: PlotPoint = {
        index: i,
        x: padX + (i / denom) * plotW,
        y: span > 0 ? padY + (1 - (value - minVal) / span) * plotH : padY + plotH / 2,
      };
      currentRun.push(plotPoint);
      lastValid = plotPoint;
    } else if (currentRun.length > 0) {
      runs.push(currentRun);
      currentRun = [];
    }
  }
  if (currentRun.length > 0) {
    runs.push(currentRun);
  }

  return (
    <svg
      data-slot="telemetry-sparkline"
      role="img"
      aria-label={ariaLabel}
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      className={cn("block shrink-0 overflow-visible", className)}
    >
      {runs.map((run) => {
        const key = `run-${run[0]!.index}`;
        if (run.length === 1) {
          const solo = run[0]!;
          return <circle key={key} cx={solo.x} cy={solo.y} r={1.25} fill={strokeColor} />;
        }
        const polylinePoints = run.map((pt) => `${pt.x.toFixed(1)},${pt.y.toFixed(1)}`).join(" ");
        return (
          <polyline
            key={key}
            points={polylinePoints}
            fill="none"
            stroke={strokeColor}
            strokeWidth={1.5}
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        );
      })}
      {highlightLast && lastValid !== null ? (
        <circle cx={lastValid.x} cy={lastValid.y} r={2} fill={strokeColor} />
      ) : null}
    </svg>
  );
}
