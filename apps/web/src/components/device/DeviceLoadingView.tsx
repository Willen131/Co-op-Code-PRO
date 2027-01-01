import { useGT } from "gt-react";
import type { ReactNode } from "react";
import { Smartphone } from "lucide-react";

import { Spinner } from "~/components/ui/spinner";

export function DeviceLoadingView(props: {
  readonly name: string;
  readonly description?: string;
  readonly stage: "opening" | "stream";
  readonly message: string;
  readonly error?: boolean;
  readonly children?: ReactNode;
}) {
  const gt = useGT();
  return (
    <div
      role={props.error ? "alert" : "status"}
      className="flex size-full items-center justify-center bg-canvas px-6 py-10"
    >
      <div className="flex w-full max-w-sm animate-surface-in flex-col items-center gap-3 rounded-xl bg-tray p-8 text-center">
        <div className="grid size-10 place-items-center rounded-full border border-hairline bg-canvas">
          <Smartphone className="size-4.5 text-text-secondary" />
        </div>
        <div className="space-y-1">
          <p className="text-sm font-semibold text-text-primary">{props.name}</p>
          {props.description ? (
            <p className="text-xs text-text-secondary">{props.description}</p>
          ) : null}
        </div>
        <div
          className={`flex items-center gap-2 text-xs ${props.error ? "text-destructive-foreground" : "text-text-muted"}`}
        >
          {!props.error ? <Spinner size="xs" /> : null}
          <span>{props.message}</span>
        </div>
        {props.children}
        {!props.error ? (
          <div
            className="flex w-24 gap-1"
            aria-label={
              props.stage === "opening"
                ? gt("Step 1 of 2: open device")
                : gt("Step 2 of 2: connect video")
            }
          >
            <span className="h-1 flex-1 rounded-full bg-emerald-accent" />
            <span
              className={`h-1 flex-1 rounded-full ${props.stage === "stream" ? "bg-emerald-accent" : "bg-track-hover"}`}
            />
          </div>
        ) : null}
      </div>
    </div>
  );
}
