import type { ScheduledTaskWebhookEndpoint } from "@coop-code/contracts";
import { mFallback, msg } from "gt-i18n";
import type { MFunctionType } from "gt-i18n/types";

export interface WebhookAddress {
  readonly address: string;
  readonly copyable: boolean;
  readonly note: string | null;
}

export function webhookAddress(
  endpoint: ScheduledTaskWebhookEndpoint,
  httpBaseUrl: string | null,
  resolve: MFunctionType = mFallback,
): WebhookAddress {
  if (httpBaseUrl && URL.canParse(httpBaseUrl)) {
    const base = new URL(httpBaseUrl);
    if (
      (base.protocol === "http:" || base.protocol === "https:") &&
      ["localhost", "127.0.0.1", "[::1]"].includes(base.hostname)
    ) {
      return { address: new URL(endpoint.path, base.origin).href, copyable: true, note: null };
    }
  }
  return { address: endpoint.path, copyable: false, note: resolve(msg("Offline")) };
}
