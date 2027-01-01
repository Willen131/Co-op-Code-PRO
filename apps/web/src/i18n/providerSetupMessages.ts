import { msg } from "gt-react";

export const PROVIDER_SETUP_MESSAGES = {
  installingHeadline: msg("Installing dependencies for the first time…"),
  installingHint: msg("First-time dependency installation may take 1–3 minutes."),
  installingElapsed: (elapsed: string) => msg("Elapsed {elapsed}", { elapsed }),
  installTimeoutHeadline: msg("Dependency installation timed out"),
  installFailedHeadline: msg("Dependency installation failed"),
  retryInstall: msg("Retry install"),
  authFailedHeadline: msg("Authentication or configuration error"),
  authFailedHint: msg("Check your API key, environment variables, or launch arguments."),
  probeFailedHeadline: msg("Agent probe failed"),
  diagnosticDetails: msg("Diagnostic details"),
  optionsLoadOnSwitch: msg("Options load on switch"),
} as const;
