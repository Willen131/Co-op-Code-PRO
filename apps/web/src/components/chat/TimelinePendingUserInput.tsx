import type { RuntimeRequestId, ScopedThreadRef } from "@coop-code/contracts";
import type { ClientSettings } from "@coop-code/contracts/settings";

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
  onChangeCustomAnswer,
  onAdvance,
  onPrevious,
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
  onChangeCustomAnswer: (questionId: string, value: string) => void;
  onAdvance: () => void;
  onPrevious: () => void;
  onDismiss: (requestId: RuntimeRequestId) => void;
}) {
  const { activePendingDraftAnswers, activePendingQuestionIndex } = usePendingUserInputDraft({
    environmentId: threadRef.environmentId,
    activeThreadId: threadRef.threadId,
    activePendingUserInput: prompt,
    supportsQuestionAttachments,
  });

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
          onChangeCustomAnswer={onChangeCustomAnswer}
          onAdvance={onAdvance}
          onPrevious={onPrevious}
          sendShortcut={sendShortcut}
          onDismiss={onDismiss}
        />
      </div>
    </div>
  );
}
