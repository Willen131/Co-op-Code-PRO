import { RefreshIcon } from "~/components/ui/refresh-icon";
import {
  ArrowLeft,
  ArrowRight,
  Bug,
  Camera,
  ExternalLink,
  MousePointerClick,
  PictureInPicture2,
} from "lucide-react";
import {
  type FormEvent,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
  useState,
} from "react";
import { T, useGT } from "gt-react";

import { Button } from "~/components/ui/button";
import { InputGroup, InputGroupAddon, InputGroupInput } from "~/components/ui/input-group";
import { Tooltip, TooltipPopup, TooltipTrigger } from "~/components/ui/tooltip";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";
import { cn } from "~/lib/utils";

interface Props {
  url: string;
  loading: boolean;
  canGoBack: boolean;
  canGoForward: boolean;
  refreshDisabled: boolean;
  inputDisabled?: boolean | undefined;
  /** Owned by the caller so its shortcut handler can focus the address bar directly. */
  urlInputRef: RefObject<HTMLInputElement | null>;
  onBack: () => void;
  onForward: () => void;
  onRefresh: () => void;
  onStopLoading: () => void;
  onSubmit: (url: string) => void;
  onOpenInBrowser?: (() => void) | undefined;
  onCapture?: ((record: boolean) => void) | undefined;
  captureDisabled?: boolean | undefined;
  recording?: boolean | undefined;
  onPictureInPicture?: (() => void) | undefined;
  pictureInPicture?: boolean | undefined;
  pictureInPictureDisabled?: boolean | undefined;
  onPickElement?: (() => void) | undefined;
  pickActive?: boolean | undefined;
  pickDisabled?: boolean | undefined;
  pickDisabledReason?: string | undefined;
  includeDiagnostics?: boolean | undefined;
  onToggleDiagnostics?: (() => void) | undefined;
  trailingActions?: ReactNode;
  leadingActions?: ReactNode;
}

const NOOP = () => {};

export function PreviewChromeRow({
  url,
  loading,
  canGoBack,
  canGoForward,
  refreshDisabled,
  inputDisabled,
  urlInputRef: inputRef,
  onBack,
  onForward,
  onRefresh,
  onStopLoading,
  onSubmit,
  onOpenInBrowser,
  onCapture,
  captureDisabled,
  recording,
  onPictureInPicture,
  pictureInPicture,
  pictureInPictureDisabled,
  onPickElement,
  pickActive,
  pickDisabled,
  pickDisabledReason,
  includeDiagnostics,
  onToggleDiagnostics,
  trailingActions,
  leadingActions,
}: Props) {
  const gt = useGT();
  const [draft, setDraft] = useState(url);
  const [inputFocused, setInputFocused] = useState(false);

  const submit = (event?: FormEvent | KeyboardEvent) => {
    event?.preventDefault();
    const next = draft.trim();
    if (next.length === 0) return;
    onSubmit(next);
    inputRef.current?.blur();
  };

  return (
    <div className="relative">
      <form
        onSubmit={submit}
        className="flex h-10 min-h-10 shrink-0 items-center gap-1.5 border-b border-hairline bg-canvas px-2.5 in-data-[preview-panel-mode=inline]:mb-2 in-data-[preview-panel-mode=inline]:h-9 in-data-[preview-panel-mode=inline]:min-h-9"
        data-surface-subheader
      >
        <div className="flex items-center gap-0.5" role="group" aria-label={gt("Navigation")}>
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  variant="ghost"
                  size="icon-sm-pill"
                  onClick={canGoBack ? onBack : NOOP}
                  disabled={!canGoBack}
                  aria-label={gt("Back", { $context: "browser navigation" })}
                  type="button"
                />
              }
            >
              <ArrowLeft />
            </TooltipTrigger>
            <TooltipPopup>
              <T context="browser navigation">Back</T>
            </TooltipPopup>
          </Tooltip>
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  variant="ghost"
                  size="icon-sm-pill"
                  onClick={canGoForward ? onForward : NOOP}
                  disabled={!canGoForward}
                  aria-label={gt("Forward", { $context: "browser navigation" })}
                  type="button"
                />
              }
            >
              <ArrowRight />
            </TooltipTrigger>
            <TooltipPopup>
              <T context="browser navigation">Forward</T>
            </TooltipPopup>
          </Tooltip>
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  variant="ghost"
                  size="icon-sm-pill"
                  onClick={refreshDisabled ? NOOP : loading ? onStopLoading : onRefresh}
                  disabled={refreshDisabled}
                  aria-label={
                    loading ? gt("Stop", { $context: "stop loading the page" }) : gt("Refresh")
                  }
                  type="button"
                />
              }
            >
              <RefreshIcon refreshing={loading} />
            </TooltipTrigger>
            <TooltipPopup>
              {loading ? gt("Stop", { $context: "stop loading the page" }) : gt("Refresh")}
            </TooltipPopup>
          </Tooltip>
        </div>

        {leadingActions}

        <div className="group/address flex h-7 min-w-0 flex-1 items-center overflow-hidden rounded-full border border-hairline bg-track px-1 transition-colors focus-within:border-border-strong focus-within:bg-canvas">
          <InputGroup variant="ghost" className="h-7 flex-1">
            <Tooltip>
              <TooltipTrigger
                render={
                  <InputGroupInput
                    ref={inputRef}
                    value={inputFocused ? draft : url}
                    onChange={(event) => setDraft(event.target.value)}
                    onFocus={() => {
                      setDraft(url);
                      setInputFocused(true);
                      queueMicrotask(() => inputRef.current?.select());
                    }}
                    onBlur={() => {
                      setInputFocused(false);
                    }}
                    onKeyDown={(event) => {
                      if (event.nativeEvent.isComposing || event.keyCode === 229) {
                        // A trusted Enter would still submit the form implicitly.
                        if (event.key === "Enter") event.preventDefault();
                        return;
                      }
                      if (event.key === "Enter") submit(event);
                      if (event.key === "Escape") {
                        event.preventDefault();
                        setDraft(url);
                        inputRef.current?.blur();
                      }
                    }}
                    placeholder={gt("Search or enter URL")}
                    aria-label={gt("Search or enter URL")}
                    data-workspace-focus-default
                    spellCheck={false}
                    disabled={inputDisabled}
                    data-preview-url-input
                    size="sm"
                  />
                }
              />
            </Tooltip>
            {onOpenInBrowser && !inputFocused ? (
              <InputGroupAddon align="inline-end">
                {}
                <span className="pointer-events-none flex opacity-0 transition-opacity focus-within:pointer-events-auto focus-within:opacity-100 group-hover/address:pointer-events-auto group-hover/address:opacity-100">
                  <Tooltip>
                    <TooltipTrigger
                      render={
                        <Button
                          variant="ghost"
                          size="icon-sm-pill"
                          onClick={onOpenInBrowser}
                          aria-label={gt("Open in system browser")}
                          type="button"
                        />
                      }
                    >
                      <ExternalLink />
                    </TooltipTrigger>
                    <TooltipPopup>
                      <T>Open in system browser</T>
                    </TooltipPopup>
                  </Tooltip>
                </span>
              </InputGroupAddon>
            ) : null}
          </InputGroup>
        </div>

        {onPickElement ? (
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  variant={pickActive ? "secondary" : "ghost"}
                  size="icon-sm-pill"
                  onClick={onPickElement}
                  disabled={pickDisabled}
                  aria-label={pickActive ? gt("Cancel annotation") : gt("Annotate preview")}
                  aria-pressed={pickActive ? "true" : "false"}
                  type="button"
                />
              }
            >
              <MousePointerClick className={cn(pickActive && "text-emerald-accent")} />
            </TooltipTrigger>
            <TooltipPopup>
              {pickDisabled && pickDisabledReason
                ? pickDisabledReason
                : pickActive
                  ? gt("Cancel annotation (Esc)")
                  : gt("Annotate elements, regions, and drawings")}
            </TooltipPopup>
          </Tooltip>
        ) : null}
        {onPickElement && onToggleDiagnostics ? (
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  variant={includeDiagnostics ? "secondary" : "ghost"}
                  size="icon-sm-pill"
                  onClick={onToggleDiagnostics}
                  aria-label={
                    includeDiagnostics
                      ? gt("Disable diagnostic mode")
                      : gt("Enable diagnostic mode")
                  }
                  aria-pressed={includeDiagnostics ? "true" : "false"}
                  type="button"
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
        ) : null}
        {onCapture ? (
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  variant={recording ? "secondary" : "ghost"}
                  size="icon-sm-pill"
                  onClick={(event) => onCapture(event.shiftKey)}
                  aria-label={recording ? gt("Stop recording") : gt("Capture screenshot")}
                  type="button"
                  className="relative"
                  disabled={captureDisabled}
                />
              }
            >
              <Camera className={cn(recording && "text-destructive")} />
              {recording ? (
                <span
                  ref={observeVisibleAnimation}
                  className="absolute right-0.5 top-0.5 size-1.5 motion-safe:animate-status-pulse rounded-full bg-destructive"
                />
              ) : null}
            </TooltipTrigger>
            <TooltipPopup>
              {recording ? gt("Stop recording") : gt("Screenshot · Shift-click to record")}
            </TooltipPopup>
          </Tooltip>
        ) : null}
        {onPictureInPicture ? (
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  variant={pictureInPicture ? "secondary" : "ghost"}
                  size="icon-sm-pill"
                  onClick={onPictureInPicture}
                  aria-label={
                    pictureInPicture ? gt("Close floating preview") : gt("Float preview over chat")
                  }
                  aria-pressed={pictureInPicture ? "true" : "false"}
                  type="button"
                  disabled={pictureInPictureDisabled}
                />
              }
            >
              <PictureInPicture2 className={cn(pictureInPicture && "text-emerald-accent")} />
            </TooltipTrigger>
            <TooltipPopup>
              {pictureInPicture ? gt("Close floating preview") : gt("Float preview over chat")}
            </TooltipPopup>
          </Tooltip>
        ) : null}
        {trailingActions}
      </form>
      <div
        aria-hidden
        data-loading={loading}
        className="preview-loading-progress pointer-events-none absolute bottom-0 left-0 z-10 h-0.5 w-full origin-left rounded-r-full bg-emerald-accent"
      />
    </div>
  );
}
