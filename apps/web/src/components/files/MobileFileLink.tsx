import { MOBILE_FILES_PATH, MobileLocatedFile } from "@coop-code/contracts";
import * as Schema from "effect/Schema";
import { useGT } from "gt-react";
import { useEffect, useState } from "react";
import { MobileSharedFiles } from "../settings/MobileSharedFiles";

const decode = Schema.decodeUnknownSync(MobileLocatedFile);

export function MobileFileLink({ absolutePath }: { absolutePath: string }) {
  const gt = useGT();
  const [location, setLocation] = useState<typeof MobileLocatedFile.Type | null>();
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Resolve links against the desktop's current sharing roots and abort when the file tab closes.
  useEffect(() => {
    const controller = new AbortController();
    async function locate() {
      const response = await fetch(MOBILE_FILES_PATH, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ action: "locate", path: absolutePath }),
        signal: controller.signal,
      });
      if (!response.ok) throw new Error();
      const value = decode(await response.json());
      if (!controller.signal.aborted) setLocation(value);
    }
    void locate().catch(() => {
      if (!controller.signal.aborted) setLocation(null);
    });
    return () => controller.abort();
  }, [absolutePath]);
  const initialLocation = location
    ? {
        root: location.root,
        parts: location.path ? location.path.split("/") : [],
        file: !location.directory,
      }
    : undefined;

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background">
      {initialLocation ? (
        <MobileSharedFiles
          embedded
          initialLocation={initialLocation}
          initialAbsolutePath={absolutePath}
        />
      ) : (
        <div className="flex min-h-0 flex-1 items-center justify-center p-4">
          <p
            className="text-sm text-muted-foreground"
            role={location === null ? "alert" : "status"}
          >
            {location === null ? gt("File or folder unavailable.") : gt("Loading…")}
          </p>
        </div>
      )}
    </div>
  );
}
