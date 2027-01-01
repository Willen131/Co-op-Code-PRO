import type { ComponentProps } from "react";

import { cn } from "../../lib/utils";

export function SettingsGroup({
  variant = "grouped",
  divided = true,
  className,
  ...props
}: ComponentProps<"div"> & {
  variant?: "grouped" | "plain" | "subcard";
  divided?: boolean;
}) {
  return (
    <div
      data-slot="settings-group"
      {...props}
      className={cn(
        "relative overflow-visible text-text-primary",
        variant === "grouped"
          ? "rounded-xl border border-hairline bg-card"
          : variant === "subcard"
            ? "rounded-xl bg-subcard"
            : "space-y-1",
        variant !== "plain" &&
          divided &&
          "*:not-first:border-t *:not-first:border-hairline [&>[data-slot=settings-row]]:rounded-none",
        className,
      )}
    />
  );
}
