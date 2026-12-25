import { useGT } from "gt-react";
import { ChevronRightIcon, RotateCcwIcon, ZapIcon } from "lucide-react";
import { type KeyboardEvent, useEffect, useRef, useState } from "react";

import { cn } from "~/lib/utils";
import {
  createReasoningCanvasController,
  type ReasoningCanvasController,
} from "./codexReasoningCanvas";
import "./codexReasoningPopover.css";

const ULTRA_QUOTA_NOTICE_MS = 1900;
const RESET_SPIN_FALLBACK_MS = 460;

export interface CodexReasoningLevelOption {
  readonly id: string;
  readonly label: string;
  readonly isDefault?: boolean | undefined;
  readonly isUltra?: boolean | undefined;
}

export interface CodexReasoningPopoverProps {
  readonly levels: ReadonlyArray<CodexReasoningLevelOption>;
  readonly selectedLevelId: string;
  readonly defaultLevelId?: string | undefined;
  readonly onSelectLevel: (levelId: string) => void;
  readonly fastMode: boolean;
  readonly fastModeSupported: boolean;
  readonly onToggleFastMode?: (() => void) | undefined;
  readonly onReset?: (() => void) | undefined;
  readonly modelName?: string | null | undefined;
  readonly onOpenModels?: (() => void) | undefined;
  readonly ariaLabel?: string | undefined;
}

function isOptionUltra(option: CodexReasoningLevelOption | undefined): boolean {
  if (!option) return false;
  if (option.isUltra !== undefined) return option.isUltra;
  return option.id.toLowerCase() === "ultra" || option.label.toLowerCase() === "ultra";
}

function capturePointer(element: HTMLElement, pointerId: number): void {
  try {
    element.setPointerCapture(pointerId);
  } catch {
    // Synthetic pointer events in headless tests may not register an active pointer id.
  }
}

function releasePointer(element: HTMLElement, pointerId: number): void {
  try {
    if (element.hasPointerCapture(pointerId)) {
      element.releasePointerCapture(pointerId);
    }
  } catch {
    // Ignore already-released synthetic pointers.
  }
}

export function CodexReasoningPopover(props: CodexReasoningPopoverProps) {
  const gt = useGT();
  const {
    levels,
    selectedLevelId,
    defaultLevelId,
    onSelectLevel,
    fastMode,
    fastModeSupported,
    onToggleFastMode,
    onReset,
    modelName,
    onOpenModels,
    ariaLabel,
  } = props;

  const sliderRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const controllerRef = useRef<ReasoningCanvasController | null>(null);

  const levelCount = levels.length;
  const matchedIndex = levels.findIndex((level) => level.id === selectedLevelId);
  const selectedIndex = matchedIndex >= 0 ? matchedIndex : 0;
  const currentLevel = levels[selectedIndex];
  const isUltra = isOptionUltra(currentLevel);

  const resolvedDefaultId =
    defaultLevelId ?? levels.find((level) => level.isDefault)?.id ?? levels[0]?.id;
  const isAtDefault = currentLevel ? currentLevel.id === resolvedDefaultId : true;
  const resetDisabled = isAtDefault && !fastMode;
  const titleTone = isUltra ? "ultra" : selectedIndex === 0 ? "muted" : "normal";

  const [prevIsUltra, setPrevIsUltra] = useState(isUltra);
  const [ultraNoticeActive, setUltraNoticeActive] = useState(false);
  const [resetSpinning, setResetSpinning] = useState(false);

  if (prevIsUltra !== isUltra) {
    setPrevIsUltra(isUltra);
    setUltraNoticeActive(isUltra);
  }

  const showUltraNotice = isUltra && ultraNoticeActive;

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- clears the temporary Ultra quota subtitle after 1900ms
  useEffect(() => {
    if (!showUltraNotice) return;
    const timerId = window.setTimeout(() => {
      setUltraNoticeActive(false);
    }, ULTRA_QUOTA_NOTICE_MS);
    return () => window.clearTimeout(timerId);
  }, [showUltraNotice]);

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- resets the spin state when animations are disabled or suppressed
  useEffect(() => {
    if (!resetSpinning) return;
    const timerId = window.setTimeout(() => {
      setResetSpinning(false);
    }, RESET_SPIN_FALLBACK_MS);
    return () => window.clearTimeout(timerId);
  }, [resetSpinning]);

  const latestSliderPropsRef = useRef({ levelCount, selectedIndex, isUltra, fastMode });

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- syncs controlled reasoning props into the imperative canvas physics controller
  useEffect(() => {
    const next = { levelCount, selectedIndex, isUltra, fastMode };
    latestSliderPropsRef.current = next;
    controllerRef.current?.syncProps(next);
  }, [levelCount, selectedIndex, isUltra, fastMode]);

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- mounts the imperative canvas loop and observers and disconnects them on unmount
  useEffect(() => {
    const canvas = canvasRef.current;
    const track = sliderRef.current;
    if (!canvas || !track) return;
    const controller = createReasoningCanvasController(canvas, track, latestSliderPropsRef.current);
    controllerRef.current = controller;
    return () => {
      controller.destroy();
      controllerRef.current = null;
    };
  }, []);

  const resolveLocalX = (clientX: number): number => {
    const element = sliderRef.current;
    if (!element) return 0;
    const rect = element.getBoundingClientRect();
    return Math.max(0, Math.min(rect.width, clientX - rect.left));
  };

  const commitIndex = (nextIndex: number | null) => {
    if (nextIndex === null) return;
    const picked = levels[nextIndex];
    if (picked && picked.id !== selectedLevelId) {
      onSelectLevel(picked.id);
    }
  };

  const handleSliderKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (levelCount === 0) return;
    let nextIndex = selectedIndex;
    if (event.key === "ArrowLeft" || event.key === "ArrowDown") {
      nextIndex = Math.max(0, selectedIndex - 1);
    } else if (event.key === "ArrowRight" || event.key === "ArrowUp") {
      nextIndex = Math.min(levelCount - 1, selectedIndex + 1);
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = Math.max(0, levelCount - 1);
    } else {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    commitIndex(nextIndex);
  };

  const handleReset = () => {
    if (resetDisabled) return;
    setResetSpinning(true);
    if (onReset) {
      onReset();
      return;
    }
    if (resolvedDefaultId && !isAtDefault) onSelectLevel(resolvedDefaultId);
    if (fastMode) onToggleFastMode?.();
  };

  const fastVisualState = fastMode ? (isUltra ? "ultra" : "standard") : "off";

  return (
    <div data-codex-reasoning-popover="" className="flex flex-col gap-2 px-4 py-3.5 select-none">
      <div className="grid grid-cols-[32px_minmax(0,1fr)_32px] items-start gap-1.5">
        <button
          type="button"
          data-codex-reasoning-icon-btn=""
          data-codex-reasoning-fast-btn=""
          data-fast-state={fastVisualState}
          aria-label={gt("Toggle fast mode")}
          aria-pressed={fastMode}
          disabled={!fastModeSupported}
          onClick={() => {
            if (fastModeSupported) onToggleFastMode?.();
          }}
          className="flex size-8 shrink-0 cursor-pointer items-center justify-center rounded-full outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset disabled:cursor-not-allowed disabled:opacity-35"
        >
          <ZapIcon
            aria-hidden="true"
            className={cn("size-4 shrink-0", fastMode && "fill-current")}
            strokeWidth={1.9}
          />
        </button>

        <div className="flex min-w-0 flex-col items-center text-center">
          <div
            data-codex-reasoning-title=""
            data-tone={titleTone}
            className="max-w-full truncate font-semibold"
          >
            {currentLevel?.label ?? ""}
          </div>

          <div
            data-codex-reasoning-subtitle-slot=""
            className="relative mt-0.5 flex h-5 w-full items-center justify-center"
          >
            {modelName ? (
              onOpenModels ? (
                <button
                  type="button"
                  data-codex-reasoning-subtitle-layer=""
                  data-codex-reasoning-model-btn=""
                  tabIndex={showUltraNotice ? -1 : 0}
                  aria-hidden={showUltraNotice || undefined}
                  onClick={onOpenModels}
                  className={cn(
                    "inline-flex max-w-full cursor-pointer items-center gap-0.5 rounded px-1 outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
                    showUltraNotice
                      ? "pointer-events-none translate-y-0.5 opacity-0"
                      : "translate-y-0 opacity-100",
                  )}
                >
                  <span className="truncate">{modelName}</span>
                  <ChevronRightIcon aria-hidden="true" className="size-3.5 shrink-0 opacity-80" />
                </button>
              ) : (
                <span
                  data-codex-reasoning-subtitle-layer=""
                  data-codex-reasoning-model-btn=""
                  aria-hidden={showUltraNotice || undefined}
                  className={cn(
                    "inline-flex max-w-full items-center gap-0.5 truncate px-1",
                    showUltraNotice
                      ? "pointer-events-none translate-y-0.5 opacity-0"
                      : "translate-y-0 opacity-100",
                  )}
                >
                  <span className="truncate">{modelName}</span>
                  <ChevronRightIcon aria-hidden="true" className="size-3.5 shrink-0 opacity-80" />
                </span>
              )
            ) : null}

            <span
              data-codex-reasoning-subtitle-layer=""
              data-codex-reasoning-quota-notice=""
              aria-live="polite"
              aria-hidden={!showUltraNotice || undefined}
              className={cn(
                "pointer-events-none absolute inset-0 flex items-center justify-center truncate font-medium",
                showUltraNotice ? "translate-y-0 opacity-100" : "-translate-y-0.5 opacity-0",
              )}
            >
              {gt("Uses quota faster")}
            </span>
          </div>
        </div>

        <button
          type="button"
          data-codex-reasoning-icon-btn=""
          data-codex-reasoning-reset-btn=""
          data-spinning={resetSpinning || undefined}
          aria-label={gt("Reset reasoning effort")}
          disabled={resetDisabled}
          onAnimationEnd={() => setResetSpinning(false)}
          onClick={handleReset}
          className="flex size-8 shrink-0 cursor-pointer items-center justify-center rounded-full outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset disabled:cursor-default disabled:opacity-30"
        >
          <RotateCcwIcon aria-hidden="true" className="size-4 shrink-0" strokeWidth={1.85} />
        </button>
      </div>

      <div
        ref={sliderRef}
        role="slider"
        tabIndex={0}
        data-codex-reasoning-slider=""
        aria-label={ariaLabel ?? gt("Reasoning effort")}
        aria-valuemin={0}
        aria-valuemax={Math.max(0, levelCount - 1)}
        aria-valuenow={selectedIndex}
        aria-valuetext={currentLevel?.label ?? ""}
        onKeyDown={handleSliderKeyDown}
        onPointerEnter={() => controllerRef.current?.setHover(true)}
        onPointerLeave={() => controllerRef.current?.setHover(false)}
        onPointerDown={(event) => {
          if (event.button !== 0 && event.pointerType === "mouse") return;
          event.currentTarget.focus({ preventScroll: true });
          capturePointer(event.currentTarget, event.pointerId);
          commitIndex(controllerRef.current?.pointerDown(resolveLocalX(event.clientX)) ?? null);
        }}
        onPointerMove={(event) => {
          commitIndex(controllerRef.current?.pointerMove(resolveLocalX(event.clientX)) ?? null);
        }}
        onPointerUp={(event) => {
          releasePointer(event.currentTarget, event.pointerId);
          commitIndex(controllerRef.current?.pointerUp(resolveLocalX(event.clientX)) ?? null);
        }}
        onPointerCancel={(event) => {
          releasePointer(event.currentTarget, event.pointerId);
          controllerRef.current?.pointerUp(null);
        }}
        className="relative flex h-12 w-full cursor-pointer touch-none items-center rounded-full outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
      >
        <canvas
          ref={canvasRef}
          aria-hidden="true"
          className="pointer-events-none -mx-3.5 block h-12 shrink-0"
        />
      </div>
    </div>
  );
}
