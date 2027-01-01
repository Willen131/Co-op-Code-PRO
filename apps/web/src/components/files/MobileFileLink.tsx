import { type MobileFileError, MobileLocatedFile } from "@coop-code/contracts";
import { fileBasename } from "@coop-code/shared/path";
import * as Schema from "effect/Schema";
import { useGT } from "gt-react";
import { useEffect, useState } from "react";
import { MobileSharedFiles } from "../settings/MobileSharedFiles";
import { MobileFileFailure, mobileFileErrorCode, requestMobileFile } from "./MobileFileError";

const decode = Schema.decodeUnknownSync(MobileLocatedFile);

const WINDOWS_DRIVE_PATH = /^([a-zA-Z]):([\\/]|$)/;

export function normalizeMobileLocateInputPath(rawPath: string): string {
  const driveMatch = rawPath.match(WINDOWS_DRIVE_PATH);
  if (driveMatch) {
    const drive = driveMatch[1]!.toUpperCase();
    const rest = rawPath
      .slice(2)
      .replaceAll("/", "\\")
      .replace(/\\{2,}/g, "\\");
    return `${drive}:${rest || "\\"}`;
  }
  if (rawPath.startsWith("\\\\")) {
    return `\\\\${rawPath
      .slice(2)
      .replaceAll("/", "\\")
      .replace(/\\{2,}/g, "\\")}`;
  }
  return rawPath;
}

interface MobileFileLinkProps {
  httpBaseUrl?: string | null | undefined;
  absolutePath: string;
  revealLine?: number | null;
  revealRequestId?: number;
}

export function MobileFileLink(props: MobileFileLinkProps) {
  const [attempt, setAttempt] = useState(0);
  const normalizedPath = normalizeMobileLocateInputPath(props.absolutePath);
  return (
    <LocatedFile
      key={JSON.stringify([attempt, props.httpBaseUrl, normalizedPath])}
      {...props}
      absolutePath={normalizedPath}
      retry={() => setAttempt((value) => value + 1)}
    />
  );
}

function LocatedFile({
  httpBaseUrl,
  absolutePath,
  revealLine = null,
  revealRequestId = 0,
  retry,
}: MobileFileLinkProps & { retry: () => void }) {
  const gt = useGT();
  const [location, setLocation] = useState<typeof MobileLocatedFile.Type>();
  const [error, setError] = useState<MobileFileError["code"]>();
  useEffect(() => {
    const controller = new AbortController();
    async function locate() {
      const response = await requestMobileFile(
        { action: "locate", path: absolutePath },
        controller.signal,
        httpBaseUrl,
      );
      const value = decode(await response.json());
      if (!controller.signal.aborted) setLocation(value);
    }
    void locate().catch((error: unknown) => {
      if (!controller.signal.aborted) setError(mobileFileErrorCode(error));
    });
    return () => controller.abort();
  }, [absolutePath, httpBaseUrl]);
  const initialLocation = location
    ? {
        root: location.root,
        parts: location.path ? location.path.split(/[\\/]/).filter(Boolean) : [],
        file: !location.directory,
      }
    : undefined;

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background">
      {initialLocation ? (
        <MobileSharedFiles
          embedded
          httpBaseUrl={httpBaseUrl}
          initialLocation={initialLocation}
          initialAbsolutePath={absolutePath}
          revealLine={revealLine}
          revealRequestId={revealRequestId}
        />
      ) : error ? (
        <MobileFileFailure name={fileBasename(absolutePath)} code={error} retry={retry} />
      ) : (
        <div className="flex min-h-0 flex-1 items-center justify-center p-4">
          <p className="text-sm text-muted-foreground" role="status">
            {gt("Loading…")}
          </p>
        </div>
      )}
    </div>
  );
}
