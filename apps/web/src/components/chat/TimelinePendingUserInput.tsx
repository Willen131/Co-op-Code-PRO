import type { RuntimeRequestId, ScopedThreadRef } from "@coop-code/contracts";
import type { ClientSettings } from "@coop-code/contracts/settings";

import { composerRequiresModifier } from "../../composer-logic";
import { isMacPlatform } from "../../lib/utils";
import type { PendingUserInput } from "../../session-logic";
import { ComposerPendingUserInputPanel } from "./ComposerPendingUserInputPanel";
import { usePendingUserInputDraft } from "./usePendingThreadRequests";

export function TimelinePendingUserInput({
  prompt,
  threadRef,
  cwd,
  disabled,
  isResponding,
  supportsQuestionAttachments,
  sendShortcut,
  onToggleOption,
  onFocusCustomAnswer,
  onDismiss,
}: {
  prompt: PendingUserInput;
  threadRef: ScopedThreadRef;
  cwd: string | undefined;
  disabled: boolean;
  isResponding: boolean;
  supportsQuestionAttachments: boolean;
  sendShortcut: ClientSettings["sendShortcut"];
  onToggleOption: (questionId: string, optionValue: string) => void;
  onFocusCustomAnswer: () => void;
  onDismiss: (requestId: RuntimeRequestId) => void;
}) {
  const { activePendingDraftAnswers, activePendingQuestionIndex, activePendingProgress } =
    usePendingUserInputDraft({
      environmentId: threadRef.environmentId,
      activeThreadId: threadRef.threadId,
      activePendingUserInput: prompt,
      supportsQuestionAttachments,
    });
  const requiresModifier = composerRequiresModifier(
    sendShortcut,
    activePendingProgress?.customAnswer ?? "",
  );

  return (
    <div className="chat-content-lane" data-timeline-pending-user-input>
      <div className="my-2 min-w-0 rounded-xl border border-hairline bg-card py-2 text-card-foreground">
        <ComposerPendingUserInputPanel
          pendingUserInputs={[prompt]}
          cwd={cwd}
          threadRef={threadRef}
          disabled={disabled}
          respondingRequestIds={isResponding ? [prompt.requestId] : []}
          answers={activePendingDraftAnswers}
          questionIndex={activePendingQuestionIndex}
          onToggleOption={onToggleOption}
          onFocusCustomAnswer={onFocusCustomAnswer}
          customAnswerShortcut={
            requiresModifier
              ? isMacPlatform(navigator.platform)
                ? "⌘ Enter"
                : "Ctrl+Enter"
              : "Enter"
          }
          onDismiss={onDismiss}
        />
      </div>
    </div>
  );
}
