import { useGT } from "gt-react";
import { ExternalLinkIcon } from "lucide-react";
import { ensureLocalApi } from "../../localApi";
import { Button } from "../ui/button";
import { toastManager } from "../ui/toast";

export function UsageDashboardButton({ url }: { url: string }) {
  const gt = useGT();
  return (
    <Button
      size="sm"
      variant="outline"
      onClick={() => {
        void ensureLocalApi()
          .shell.openExternal(url)
          .catch(() => {
            toastManager.add({ type: "error", title: gt("Unable to open link.") });
          });
      }}
    >
      {gt("Open dashboard")}
      <ExternalLinkIcon />
    </Button>
  );
}
