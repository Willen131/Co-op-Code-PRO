import { DEFAULT_HOSTED_APP_URL } from "@coop-code/shared/connectAuth";

import { setPairingTokenOnUrl } from "@coop-code/shared/remote";

export interface HostedPairingRequest {
  readonly host: string;
  readonly token: string;
  readonly label: string;
}

export type HostedAppChannel = "latest" | "nightly";

export function configuredHostedAppUrl(): string {
  const url = typeof window === "undefined" ? undefined : window.location;
  return url && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname)
    ? url.origin
    : DEFAULT_HOSTED_APP_URL;
}

export function isHostedStaticApp(_url?: URL): boolean {
  return false;
}

export function readHostedPairingRequest(_url?: URL): HostedPairingRequest | null {
  return null;
}

export function hasHostedPairingRequest(url: URL = new URL(window.location.href)): boolean {
  return readHostedPairingRequest(url) !== null;
}

export function buildHostedPairingUrl(input: {
  readonly host: string;
  readonly token: string;
  readonly label?: string | null;
}): string {
  const url = new URL("/pair", configuredHostedAppUrl());
  url.searchParams.set("host", input.host);

  const label = input.label?.trim();
  if (label) {
    url.searchParams.set("label", label);
  }

  return setPairingTokenOnUrl(url, input.token).toString();
}
