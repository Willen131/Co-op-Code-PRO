import { scopeProjectRef } from "@coop-code/client-runtime/environment";
import type { ScopedThreadRef } from "@coop-code/contracts";
import { T, useGT } from "gt-react";
import { Bug, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import {
  ComposerSpeechButton,
  ComposerSpeechRecordingPill,
} from "~/components/chat/ComposerSpeechButton";
import { VoiceInputSetup } from "~/components/chat/VoiceInputSetup";
import { isCommandPaletteOpen } from "~/commandPaletteBus";
import { Button } from "~/components/ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "~/components/ui/tooltip";
import { useComposerDraftStore } from "~/composerDraftStore";
import { mergePreviewAnnotationComment } from "~/lib/previewAnnotation";
import { cn } from "~/lib/utils";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";
import { useDictationShortcut } from "~/speech/useDictationShortcut";
import { useEnvironmentSpeechInput } from "~/speech/useEnvironmentSpeechInput";
import { useProject, useThreadShell } from "~/state/entities";

interface PreviewRemotePickBarProps {
  readonly threadRef: ScopedThreadRef;
  readonly tabId: string;
  readonly sessionId: string;
  readonly keybindings: Parameters<typeof useDictationShortcut>[0]["keybindings"];
  readonly includeDiagnostics: boolean;
  readonly onToggleDiagnostics: () => void;
  readonly onVoiceDraftChange: (text: string) => void;
  readonly onCancel: () => void;
}

export function PreviewRemotePickBar({
  threadRef,
  tabId,
  sessionId,
  keybindings,
  includeDiagnostics,
  onToggleDiagnostics,
  onVoiceDraftChange,
  onCancel,
}: PreviewRemotePickBarProps) {
  const gt = useGT();
  const thread = useThreadShell(threadRef);
  const draftThread = useComposerDraftStore((store) => store.getDraftThreadByRef(threadRef));
  const projectId = thread?.projectId ?? draftThread?.projectId ?? null;
  const project = useProject(
    projectId ? scopeProjectRef(threadRef.environmentId, projectId) : null,
  );
  const [note, setNote] = useState("");
  const noteRef = useRef("");
  const barRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const onVoiceDraftChangeRef = useRef(onVoiceDraftChange);
  const onCancelRef = useRef(onCancel);
  useEffect(() => {
    onVoiceDraftChangeRef.current = onVoiceDraftChange;
    onCancelRef.current = onCancel;
  });

  const ownerKey = JSON.stringify(["preview-remote-pick", threadRef, tabId, sessionId]);
  const speech = useEnvironmentSpeechInput({
    environmentId: threadRef.environmentId,
    projectId,
    projectName: project?.title,
    ownerKey,
    offerSetup: true,
    readDraft: () => ({
      text: noteRef.current,
      selection: {
        start: inputRef.current?.selectionStart ?? noteRef.current.length,
        end: inputRef.current?.selectionEnd ?? noteRef.current.length,
      },
    }),
    commitDraft: (next, selection) => {
      noteRef.current = next;
      setNote(next);
      onVoiceDraftChangeRef.current(next);
      requestAnimationFrame(() => {
        if (inputRef.current && document.activeElement === inputRef.current) {
          inputRef.current.setSelectionRange(selection.start, selection.end);
        }
      });
    },
  });

  const shortcutLabel = useDictationShortcut({
    keybindings,
    speech,
    disabled: speech.setup.open,
    terminalOpen: false,
    modelPickerOpen: false,
    previewFocus: true,
    targetRef: barRef,
    ownsFocus: () => {
      const active = document.activeElement;
      if (!(active instanceof Node)) return false;
      if (active instanceof Element && active.closest('[role="dialog"], [role="alertdialog"]')) {
        return false;
      }
      const bar = barRef.current;
      if (!bar) return false;
      const previewRoot = bar.closest("[data-preview-view]") ?? bar;
      return previewRoot.contains(active);
    },
  });

  const speechPreviewText = speech.preview
    ? `${speech.preview.committed}${speech.preview.tentative}`
    : "";
  const effectiveNote = speechPreviewText
    ? mergePreviewAnnotationComment(note, speechPreviewText)
    : note;

  useEffect(() => {
    onVoiceDraftChangeRef.current(effectiveNote);
  }, [effectiveNote]);

  const speechRef = useRef(speech);
  useEffect(() => {
    speechRef.current = speech;
  });

  useEffect(() => {
    return () => {
      speechRef.current.cancel();
    };
  }, []);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return;
      if (event.key !== "Escape") return;
      if (isCommandPaletteOpen() || speechRef.current.setup.open) return;
      const bar = barRef.current;
      if (!bar) return;
      const previewRoot = bar.closest("[data-preview-view]") ?? bar;
      const node =
        event.target instanceof Node && event.target !== document
          ? event.target
          : document.activeElement;
      if (!node || node === document.body || node === document.documentElement) {
        if (document.querySelector('[role="dialog"], [role="alertdialog"]') !== null) return;
      } else {
        if (node instanceof Element && node.closest('[role="dialog"], [role="alertdialog"]')) {
          return;
        }
        if (!previewRoot.contains(node)) return;
      }
      event.preventDefault();
      const { phase } = speechRef.current.state;
      if (phase !== "idle" && phase !== "error") {
        speechRef.current.cancel();
        return;
      }
      onCancelRef.current();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const speechActive = speech.state.phase !== "idle";

  return (
    <>
      <div
        ref={barRef}
        role="region"
        aria-label={gt("Remote element picker")}
        data-preview-remote-pick-bar
        className="flex shrink-0 flex-wrap items-center gap-2 border-b border-hairline bg-canvas/95 px-3 py-1.5"
      >
        <div className="flex shrink-0 items-center gap-2 text-xs font-medium text-foreground">
          <span
            ref={observeVisibleAnimation}
            aria-hidden
            className="size-2 shrink-0 rounded-full bg-emerald-accent motion-safe:animate-status-pulse"
          />
          <span>
            <T>Click an element to annotate</T>
          </span>
        </div>

        <input
          ref={inputRef}
          type="text"
          value={effectiveNote}
          disabled={speech.freezesEditor}
          onChange={(event) => {
            const next = event.target.value;
            noteRef.current = next;
            setNote(next);
            onVoiceDraftChangeRef.current(next);
          }}
          placeholder={gt("Speak or type a note to attach…")}
          aria-label={gt("Annotation voice note")}
          className="h-7 min-w-36 flex-1 rounded-md border border-hairline bg-track px-2.5 text-xs text-foreground placeholder:text-muted-foreground focus:border-border-strong focus:bg-canvas focus:outline-none disabled:opacity-70"
        />

        {speechActive ? (
          <ComposerSpeechRecordingPill
            size="compact"
            state={speech.state}
            progress={null}
            ownerKey={ownerKey}
            level={speech.level}
            recordingStartedAt={speech.recordingStartedAt}
            onStart={() => void speech.start()}
            onStop={() => void speech.stop()}
            onCancel={speech.cancel}
            onSkipPostProcessing={speech.skipPostProcessing}
          />
        ) : speech.available ? (
          <ComposerSpeechButton
            size="compact"
            state={speech.state}
            shortcutLabel={shortcutLabel}
            onStart={() => void speech.start()}
          />
        ) : null}

        <Tooltip>
          <TooltipTrigger
            render={
              <Button
                type="button"
                size="icon-xs"
                variant={includeDiagnostics ? "secondary" : "ghost"}
                aria-label={
                  includeDiagnostics ? gt("Disable diagnostic mode") : gt("Enable diagnostic mode")
                }
                aria-pressed={includeDiagnostics ? "true" : "false"}
                onClick={onToggleDiagnostics}
              />
            }
          >
            <Bug className={cn(includeDiagnostics && "text-emerald-accent")} />
          </TooltipTrigger>
          <TooltipPopup>
            {includeDiagnostics
              ? gt("Diagnostic mode includes local DOM and computed layout")
              : gt("Include local DOM and computed layout with annotations")}
          </TooltipPopup>
        </Tooltip>

        <Button
          type="button"
          size="xs"
          variant="ghost"
          aria-label={gt("Cancel annotation")}
          onClick={onCancel}
        >
          <X className="size-3.5" />
          <T>Cancel</T>
        </Button>
      </div>

      <VoiceInputSetup
        environmentId={speech.transcriptionEnvironmentId}
        open={speech.setup.open}
        step={speech.setup.step}
        status={speech.status}
        model={speech.setup.model}
        language={speech.setup.language}
        downloading={speech.setup.downloading}
        error={speech.setup.error}
        onOpenChange={speech.setup.setOpen}
        onRetryCatalog={speech.setup.retryCatalog}
        onDownload={() => void speech.setup.download()}
        onCancelDownload={() => void speech.setup.cancelDownload()}
        onStartRecording={() => void speech.setup.startRecording()}
      />
    </>
  );
}
