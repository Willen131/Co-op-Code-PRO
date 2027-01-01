import { describe, expect, it } from "@effect/vitest";

import {
  classifyApplicationActiveWakeup,
  isLongResumeWakeup,
  LONG_RESUME_HIDDEN_THRESHOLD_MS,
  nativeResumeWakeup,
  reachesConnectionSupervisor,
  resetsRetryBackoff,
  shouldResubscribeAfterWakeup,
} from "./wakeups.ts";

describe("ConnectionWakeups helpers", () => {
  it("classifies brief vs long hidden resumes at the threshold", () => {
    expect(classifyApplicationActiveWakeup(undefined)).toBe("application-active");
    expect(classifyApplicationActiveWakeup(0)).toBe("application-active");
    expect(classifyApplicationActiveWakeup(LONG_RESUME_HIDDEN_THRESHOLD_MS - 1)).toBe(
      "application-active",
    );
    expect(classifyApplicationActiveWakeup(LONG_RESUME_HIDDEN_THRESHOLD_MS)).toBe(
      "application-active-long",
    );
    expect(classifyApplicationActiveWakeup(LONG_RESUME_HIDDEN_THRESHOLD_MS + 60_000)).toBe(
      "application-active-long",
    );
  });

  it("maps native suspend/power resumes to application-active-long", () => {
    expect(nativeResumeWakeup("suspend")).toBe("application-active-long");
    expect(nativeResumeWakeup("power")).toBe("application-active-long");
    expect(isLongResumeWakeup("application-active-long")).toBe(true);
    expect(isLongResumeWakeup("application-active")).toBe(false);
    expect(isLongResumeWakeup("application-active-probe")).toBe(false);
  });

  it("propagates application-active-long through supervisor, retry, and resubscription gates", () => {
    expect(reachesConnectionSupervisor("application-active-long")).toBe(true);
    expect(resetsRetryBackoff("application-active-long")).toBe(true);
    expect(shouldResubscribeAfterWakeup("application-active-long")).toBe(true);
    expect(reachesConnectionSupervisor("application-focused")).toBe(false);
  });
});
