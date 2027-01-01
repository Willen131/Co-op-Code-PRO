import type { VoiceInputState } from "@coop-code/client-runtime/voice-input";
import { msg, useGT, useMessages } from "gt-react";
import { CheckIcon, MicIcon, XIcon } from "lucide-react";
import { memo, useEffect, useState, type PointerEvent, type ReactElement } from "react";

import { useVoiceTranscriptionDestination } from "~/speech/useEnvironmentSpeechInput";
import {
  useRetainedVoiceInputSession,
  useVoiceInputSessionActivity,
} from "~/speech/voiceInputSession";
import { VoiceInputErrorPill } from "./VoiceInputErrorPill";
import { VoiceInputPill } from "./VoiceInputPill";
import { VoiceLevelLine } from "./VoiceLevelLine";
import { m, type MessageResolver } from "~/i18n/messages";
import { cn } from "~/lib/utils";
import { visibleSecondTick } from "~/lib/visibleClock";
import { Button } from "../ui/button";
import { Spinner } from "../ui/spinner";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

type DownloadProgress = { downloaded: number; total: number } | null;

const keepFocus = (event: PointerEvent) => event.preventDefault();

/** One short status line per phase; also mirrored into the preview annotation editor. */
export function resolveSpeechPresentation(
  state: VoiceInputState,
  progress: DownloadProgress,
  resolve: MessageResolver = m,
): { status: string | null; active: boolean } {
  switch (state.phase) {
    case "idle":
      return { status: null, active: false };
    case "error":
      return { status: state.error ?? resolve(msg("Voice input failed")), active: false };
    case "preparing":
      return {
        status: progress
          ? resolve(
              msg("Downloading model {percent}%", {
                percent: Math.round((progress.downloaded / Math.max(1, progress.total)) * 100),
              }),
            )
          : resolve(msg("Starting…")),
        active: true,
      };
    case "recording":
      return {
        status: resolve(msg("Recording", { $context: "voice input status" })),
        active: true,
      };
    case "transcribing":
      return { status: resolve(msg("Transcribing…")), active: true };
    case "post-processing":
      return { status: resolve(msg("Cleaning up…")), active: true };
  }
}

function formatElapsed(seconds: number) {
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

/** Subscribes directly to the voice session's activity store so audio-level frames never re-render parent composer trees. */
const IsolatedSessionVoiceLevel = memo(function IsolatedSessionVoiceLevel(props: {
  ownerKey: string;
}) {
  const { prepared, grantId } = useVoiceTranscriptionDestination();
  const session = useRetainedVoiceInputSession({ prepared, grantId });
  const activity = useVoiceInputSessionActivity(session, props.ownerKey);
  const history = session?.getLevelHistory();
  const [fallback] = useState(() => new Float32Array(64));
  return (
    <VoiceLevelLine
      revision={activity.levels}
      history={history ?? fallback}
      fadeEdges
      className="h-4 w-full text-foreground"
    />
  );
});

const RecordingStatus = memo(function RecordingStatus(props: {
  ownerKey?: string | null | undefined;
  level?: number | undefined;
  levels?: number | undefined;
  levelHistory?: Float32Array | undefined;
  recordingStartedAt?: number | null | undefined;
  recordingLimitSeconds?: number | undefined;
}) {
  const { recordingStartedAt } = props;
  const numericLevel = props.level ?? 0;
  const [fallbackMeter, setFallbackMeter] = useState(() => ({
    level: numericLevel,
    revision: 0,
    history: new Float32Array(64),
  }));
  if (!props.ownerKey && props.levelHistory === undefined && fallbackMeter.level !== numericLevel) {
    const nextHistory = new Float32Array(fallbackMeter.history);
    nextHistory.copyWithin(0, 1);
    nextHistory[nextHistory.length - 1] = numericLevel;
    setFallbackMeter({
      level: numericLevel,
      revision: fallbackMeter.revision + 1,
      history: nextHistory,
    });
  }
  const [elapsedSeconds, setElapsedSeconds] = useState(() =>
    recordingStartedAt ? Math.max(0, Math.floor((Date.now() - recordingStartedAt) / 1_000)) : 0,
  );

  useEffect(() => {
    const startedAt = recordingStartedAt ?? Date.now();
    return visibleSecondTick.subscribe(() =>
      setElapsedSeconds(Math.max(0, Math.floor((Date.now() - startedAt) / 1_000))),
    );
  }, [recordingStartedAt]);

  return (
    <>
      <span aria-hidden className="size-2 shrink-0 rounded-full bg-destructive" />
      <span className="shrink-0 text-xs text-muted-foreground tabular-nums">
        {formatElapsed(elapsedSeconds)}
        {props.recordingLimitSeconds !== undefined
          ? ` / ${formatElapsed(props.recordingLimitSeconds)}`
          : ""}
      </span>
      <div className="me-1.5 flex w-16 min-w-0 shrink grow">
        {props.ownerKey ? (
          <IsolatedSessionVoiceLevel ownerKey={props.ownerKey} />
        ) : (
          <VoiceLevelLine
            revision={props.levelHistory ? (props.levels ?? 0) : fallbackMeter.revision}
            history={props.levelHistory ?? fallbackMeter.history}
            fadeEdges
            className="h-4 w-full text-foreground"
          />
        )}
      </div>
    </>
  );
});

function ShortcutTooltip(props: {
  label: string;
  shortcut?: string | null | undefined;
  children: ReactElement;
}) {
  return (
    <Tooltip>
      <TooltipTrigger render={props.children} />
      <TooltipPopup side="top">
        {props.label}
        {props.shortcut ? ` (${props.shortcut})` : ""}
      </TooltipPopup>
    </Tooltip>
  );
}

export function ComposerSpeechButton(props: {
  state: VoiceInputState;
  shortcutLabel?: string | null;
  disabled?: boolean;
  /** Compact matches the `xs` buttons beside text-field editors. */
  size?: "default" | "compact";
  onStart(): void;
}) {
  const gt = useGT();
  if (props.state.phase !== "idle") return null;
  const label = gt("Start voice input");

  return (
    <ShortcutTooltip label={label} shortcut={props.shortcutLabel}>
      <Button
        type="button"
        size={props.size === "compact" ? "icon-xs" : "icon-sm"}
        variant="ghost"
        aria-label={label}
        disabled={props.disabled}
        onPointerDown={keepFocus}
        onClick={() => {
          if (!props.disabled) props.onStart();
        }}
        className="shrink-0"
      >
        <MicIcon />
      </Button>
    </ShortcutTooltip>
  );
}

export const ComposerSpeechRecordingPill = memo(function ComposerSpeechRecordingPill(props: {
  state: VoiceInputState;
  progress: DownloadProgress;
  finishShortcutLabel?: string | null;
  cancelShortcutLabel?: string | null;
  ownerKey?: string | null | undefined;
  level?: number | undefined;
  levels?: number | undefined;
  levelHistory?: Float32Array | undefined;
  recordingStartedAt?: number | null | undefined;
  recordingLimitSeconds?: number | undefined;
  /** Compact matches the `xs` buttons beside text-field editors. */
  size?: "default" | "compact";
  onStart(): void;
  disabled?: boolean;
  onStop(): void;
  onCancel(): void;
  onSkipPostProcessing(): void;
}) {
  const gt = useGT();
  const m = useMessages();
  const { phase } = props.state;
  const compact = props.size === "compact";
  if (phase === "error") {
    return (
      <VoiceInputErrorPill
        size={props.size}
        error={props.state.error}
        errorAction={props.state.errorAction}
        errorCode={props.state.errorCode}
        disabled={props.disabled ?? false}
        cancelShortcutLabel={props.cancelShortcutLabel ?? null}
        onRetry={props.onStart}
        onDismiss={props.onCancel}
      />
    );
  }
  const presentation = resolveSpeechPresentation(props.state, props.progress, m);
  if (!presentation.active) return null;
  const recording = phase === "recording";
  const trailing = recording || phase === "post-processing";

  return (
    <VoiceInputPill size={props.size}>
      <ShortcutTooltip label={gt("Cancel voice input")} shortcut={props.cancelShortcutLabel}>
        <Button
          type="button"
          size={compact ? "icon-xs" : "icon-sm-pill"}
          variant="ghost"
          aria-label={gt("Cancel voice input")}
          onPointerDown={keepFocus}
          onClick={props.onCancel}
          className="shrink-0"
        >
          <XIcon />
        </Button>
      </ShortcutTooltip>
      <div
        className={cn(
          "flex min-w-0 flex-1 items-center gap-2 overflow-hidden",
          !trailing && "pe-2.5",
        )}
        role="status"
        aria-live={recording ? "off" : "polite"}
        aria-label={presentation.status ?? undefined}
      >
        {recording ? (
          <RecordingStatus
            ownerKey={props.ownerKey}
            level={props.level}
            levels={props.levels}
            levelHistory={props.levelHistory}
            recordingStartedAt={props.recordingStartedAt}
            recordingLimitSeconds={props.recordingLimitSeconds}
          />
        ) : (
          <>
            <Spinner aria-hidden size="sm" tone="muted" className="shrink-0" />
            <span className="min-w-0 truncate text-sm text-muted-foreground">
              {presentation.status}
            </span>
          </>
        )}
      </div>
      {phase === "post-processing" ? (
        <Button
          type="button"
          size={compact ? "xs" : "sm-pill"}
          variant="ghost"
          onPointerDown={keepFocus}
          onClick={props.onSkipPostProcessing}
          className="shrink-0"
        >
          {gt("Skip", { $context: "verb, skips cleaning up the transcript" })}
        </Button>
      ) : recording ? (
        <ShortcutTooltip label={gt("Finish voice input")} shortcut={props.finishShortcutLabel}>
          <Button
            type="button"
            size={compact ? "icon-xs" : "icon-sm-pill"}
            aria-label={gt("Finish voice input")}
            onPointerDown={keepFocus}
            onClick={props.onStop}
            className="shrink-0"
          >
            <CheckIcon />
          </Button>
        </ShortcutTooltip>
      ) : null}
    </VoiceInputPill>
  );
});
