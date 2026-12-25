import type {
  EnvironmentId,
  OrchestrationV2GetNativeChildWorkResult,
  ThreadId,
} from "@coop-code/contracts";
import { T } from "gt-react";
import { ListTreeIcon } from "lucide-react";
import { useRef, useState } from "react";

import { orchestrationEnvironment } from "../../state/orchestration";
import { useEnvironmentQuery } from "../../state/query";
import { Button } from "../ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { ExpandedImageDialog } from "./ExpandedImageDialog";
import { expandedImageKey, type ExpandedImagePreview } from "./ExpandedImagePreview";
import { NativeChildWorkTimeline } from "./nativeChildWorkTimeline";

const ownedPreviewUrl = (preview: ExpandedImagePreview | null): string | null => {
  const item = preview?.images[preview.index];
  return item?.ownsSrc === true ? item.src : null;
};

/** Read-only view of what a provider-native subagent's children did. Loads only while open. */
export function NativeChildWorkDialog(props: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
}) {
  const [open, setOpen] = useState(false);
  const [expandedPreview, setExpandedPreview] = useState<ExpandedImagePreview | null>(null);
  const previewRef = useRef<ExpandedImagePreview | null>(null);
  const suppressOuterDismissRef = useRef(false);

  const updateExpandedPreview = (next: ExpandedImagePreview | null) => {
    const prevUrl = ownedPreviewUrl(previewRef.current);
    previewRef.current = next;
    setExpandedPreview(next);
    if (prevUrl !== null && prevUrl !== ownedPreviewUrl(next)) {
      URL.revokeObjectURL(prevUrl);
    }
  };

  const handleClosePreview = () => {
    suppressOuterDismissRef.current = true;
    queueMicrotask(() => {
      suppressOuterDismissRef.current = false;
    });
    updateExpandedPreview(null);
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(nextOpen, eventDetails) => {
        if (
          !nextOpen &&
          (expandedPreview !== null || suppressOuterDismissRef.current) &&
          (eventDetails.reason === "escape-key" || eventDetails.reason === "outside-press")
        ) {
          eventDetails.cancel();
          return;
        }
        if (!nextOpen) {
          updateExpandedPreview(null);
        }
        setOpen(nextOpen);
      }}
    >
      <Button size="sm-pill" variant="ghost" onClick={() => setOpen(true)}>
        <ListTreeIcon />
        <span className="@max-[420px]/composer-surface:sr-only">
          <T>Subagent work</T>
        </span>
      </Button>
      <DialogPopup className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>
            <T>Subagent work</T>
          </DialogTitle>
          <DialogDescription>
            <T>Read only. These subagents cannot take messages.</T>
          </DialogDescription>
        </DialogHeader>
        {open ? (
          <NativeChildWorkContent
            environmentId={props.environmentId}
            threadId={props.threadId}
            onImageExpand={updateExpandedPreview}
          />
        ) : null}
      </DialogPopup>
      {expandedPreview !== null ? (
        <ExpandedImageDialog
          key={expandedImageKey(expandedPreview)}
          preview={expandedPreview}
          onClose={handleClosePreview}
        />
      ) : null}
    </Dialog>
  );
}

function NativeChildWorkContent(props: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly onImageExpand: (preview: ExpandedImagePreview) => void;
}) {
  const [expandedKeys, setExpandedKeys] = useState<ReadonlySet<string>>(() => new Set());
  const query = useEnvironmentQuery<OrchestrationV2GetNativeChildWorkResult, unknown>(
    orchestrationEnvironment.nativeChildWork({
      environmentId: props.environmentId,
      input: { threadId: props.threadId },
    }),
  );
  const children = query.data?.children;

  const toggleKey = (key: string) => {
    setExpandedKeys((previous) => {
      const next = new Set(previous);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  return (
    <>
      <DialogPanel>
        {query.error !== null ? (
          <p className="rounded-xl border border-destructive/30 bg-error-surface px-4 py-3 text-sm text-destructive-foreground">
            {query.error}
          </p>
        ) : children === undefined ? (
          <p className="rounded-xl border border-hairline bg-subcard px-4 py-3 text-sm text-text-muted">
            <T>Loading…</T>
          </p>
        ) : children.length === 0 ? (
          <p className="rounded-xl border border-hairline bg-subcard px-4 py-3 text-sm text-text-muted">
            <T>The provider has no record of which subagents this call started.</T>
          </p>
        ) : (
          <div className="flex min-w-0 flex-col gap-4">
            {children.map((child) => (
              <div
                key={child.conversationId}
                className="rounded-xl border border-hairline bg-subcard p-3.5"
              >
                <NativeChildWorkTimeline
                  child={child}
                  expandedKeys={expandedKeys}
                  onToggleKey={toggleKey}
                  onImageExpand={props.onImageExpand}
                />
              </div>
            ))}
          </div>
        )}
      </DialogPanel>
      <DialogFooter variant="bare">
        <Button size="sm-pill" variant="outline" disabled={query.isPending} onClick={query.refresh}>
          <T>Refresh</T>
        </Button>
      </DialogFooter>
    </>
  );
}
