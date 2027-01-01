import { MOBILE_FILES_PATH, MobileFileError, type MobileFileRequest } from "@coop-code/contracts";
import * as Schema from "effect/Schema";
import { useGT } from "gt-react";
import { Button } from "../ui/button";

const isMobileFileError = Schema.is(MobileFileError);

export async function requestMobileFile(
  request: typeof MobileFileRequest.Type,
  signal: AbortSignal,
  httpBaseUrl?: string | null,
) {
  const url = httpBaseUrl ? new URL(MOBILE_FILES_PATH, httpBaseUrl).href : MOBILE_FILES_PATH;
  const response = await fetch(url, {
    method: "POST",
    credentials: "same-origin",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(request),
    signal,
  });
  if (response.ok) return response;
  const failure: unknown = await response.json().catch(() => null);
  const code = isMobileFileError(failure)
    ? failure.code
    : response.status === 401 || response.status === 403
      ? "unauthorized"
      : "unavailable";
  throw Object.assign(new Error(code), { code });
}

export function mobileFileErrorCode(error: unknown): MobileFileError["code"] {
  return isMobileFileError(error) ? error.code : "unavailable";
}

export function MobileFileFailure({
  name,
  code,
  retry,
}: {
  name: string;
  code: MobileFileError["code"];
  retry: () => void;
}) {
  const gt = useGT();
  const messages = {
    outside_shared_roots: gt(
      "This path is outside the shared folders. On the desktop, add its folder in Mobile access settings.",
    ),
    blocked_private_file: gt("Private files cannot be shared. Open this file on the desktop."),
    too_large: gt("This file exceeds the mobile transfer limit. Open it on the desktop."),
    not_found: gt("File or folder not found. Check the path on the desktop and retry."),
    unauthorized: gt("Access expired. Pair this phone again from the desktop."),
    invalid_request: gt("Check the file link and open it again."),
    file_changed: gt("The file changed while loading. Retry to read the latest version."),
    unavailable: gt("Check the desktop connection and retry."),
  } satisfies Record<MobileFileError["code"], string>;
  return (
    <div className="scrollbar-gutter-both flex min-h-0 flex-1 flex-col items-center justify-center gap-3 overflow-auto p-4 text-center">
      <div role="alert" className="text-sm text-muted-foreground">
        <p className="break-all font-medium text-foreground">{name}</p>
        <p>{messages[code]}</p>
      </div>
      <Button variant="outline" size="sm" onClick={retry}>
        {gt("Retry")}
      </Button>
    </div>
  );
}
