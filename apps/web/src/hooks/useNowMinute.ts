import { minuteTick } from "@coop-code/client-runtime/clock";
import { useSyncExternalStore } from "react";

const skipMinuteTicks = () => () => {};

export function useNowMinute(enabled = true): string {
  return useSyncExternalStore(
    enabled ? minuteTick.subscribe : skipMinuteTicks,
    minuteTick.getSnapshot,
    minuteTick.getSnapshot,
  );
}
