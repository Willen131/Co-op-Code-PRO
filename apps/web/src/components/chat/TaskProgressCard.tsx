import {
  deriveProviderSubagentStatus,
  deriveThreadActivityRun,
} from "@coop-code/client-runtime/state/thread-execution";
import {
  collectToolFilePaths,
  dynamicToolTitle,
  searchToolLabelParts,
} from "@coop-code/shared/toolActivity";
import {
  commandDisplayText,
  commandProgramName,
} from "@coop-code/client-runtime/work-log/command-label";
import type { CommandOutputView } from "@coop-code/client-runtime/state/command-output";
import {
  turnItemDetailRevision,
  turnItemOutputText,
} from "@coop-code/client-runtime/work-log/item-detail";
import { containsActivityCredential } from "@coop-code/shared/activityPrivacy";
import { resolveCoopMcpToolPresentation } from "@coop-code/shared/coopMcpToolPresentation";
import { normalizePlanStepStatus } from "@coop-code/shared/planToolNormalizer";
import { commandIndicatesFailure } from "@coop-code/shared/toolOutput";
import { scopeThreadRef } from "@coop-code/client-runtime/environment";
import { formatSubagentDisplayTitle } from "@coop-code/client-runtime/state/subagent-display";
import { derivePendingThreadRequests } from "@coop-code/client-runtime/state/thread-requests";
import { useAtomValue } from "@effect/atom-react";
import {
  hasToolBudgetWrapThreadTag,
  parseModelFallbackNoticeThreadTag,
  type EnvironmentId,
  type OrchestrationV2LaunchPhase,
  type OrchestrationV2Subagent,
  type ServerProvider,
  type ThreadId,
} from "@coop-code/contracts";
import * as Predicate from "effect/Predicate";
import { useGT, useMessages } from "gt-react";
import {
  ArrowUpRightIcon,
  ChevronDownIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ListChecksIcon,
} from "lucide-react";
import { memo, type ReactNode, useState } from "react";
import { cn } from "~/lib/utils";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";
import { connectionRetryLabel } from "../../session-logic";
import { useQuietThreadProjection, useQuietThreadShells } from "../../state/entities";
import { useTurnItemDetail } from "../../state/queries";
import { orchestrationEnvironment } from "../../state/orchestration";
import { serverEnvironment } from "../../state/server";
import {
  brandProviderInstanceEntries,
  deriveProviderInstanceEntries,
  hasInstanceBadge,
  shouldShowInstanceBadge,
} from "../../providerInstances";
import { useClientSettings } from "../../hooks/useSettings";
import { useEnvironmentQuery } from "../../state/query";
import { Badge } from "../ui/badge";
import { InlineButton } from "../ui/button";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import { unwrapDynamicToolFields } from "./coopGatewayTool.logic";
import {
  extractTaskPlanToolSummary,
  groupRelayDelegatedSubagents,
  isSubagentInProgress,
  useTaskProgress,
  isTaskInProgress,
  partitionDelegatedTasks,
  taskActivityStatus,
  type Activity,
  type MergedDelegatedSubagentGroup,
  type TaskProgress,
  type TaskProgressStatus,
} from "./taskProgress.logic";
import { ThreadRelationshipIcon, threadRelationshipStatusLabel } from "./ThreadRelationshipIcon";
import { useCommandOutputStreaming } from "./CommandOutputPanel";
import {
  useTaskProgressWorkHistory,
  type TaskProgressDeferredWork,
} from "./useTaskProgressWorkHistory";
import type { TaskPlanItem, TaskPlanState, TaskStepStatus } from "./taskPlan.types";
import "./taskProgressCard.css";

type TaskProgressWithPlan = TaskProgress & {
  readonly plan?: TaskPlanState | null | undefined;
};

function normalizeTaskStepStatus(status: TaskStepStatus | TaskProgressStatus): TaskStepStatus {
  return status === "queued" ? "in_progress" : normalizePlanStepStatus(status);
}

function resolveTaskPlanSteps(progress: TaskProgressWithPlan): readonly TaskPlanItem[] {
  if (progress.plan?.steps.length) return progress.plan.steps;
  if (progress.planSteps?.length) return progress.planSteps;
  return progress.steps.map((step) => ({
    id: step.id,
    title: step.text,
    status: normalizeTaskStepStatus(step.status),
  }));
}

function stoppedPlanSteps(steps: readonly TaskPlanItem[]): readonly TaskPlanItem[] {
  // A live turn can promote the first pending step before the provider reports it running.
  const fallback = steps.every((step) => step.status === "pending" || step.status === "completed")
    ? steps.find((step) => step.status === "pending")
    : undefined;
  return steps.map((step) =>
    step.status === "in_progress" || step === fallback ? { ...step, status: "stopped" } : step,
  );
}

function LaunchPhaseLabel({ phase }: { readonly phase: OrchestrationV2LaunchPhase }) {
  const gt = useGT();
  switch (phase) {
    case "queued_for_slot":
      return gt("Queued for slot");
    case "rate_limited_backoff":
      return gt("Rate limited");
    case "starting":
      return gt("Starting");
  }
}

function LaunchPhaseDetail({ phase }: { readonly phase: OrchestrationV2LaunchPhase }) {
  const gt = useGT();
  switch (phase) {
    case "queued_for_slot":
      return gt("Waiting for an available slot");
    case "rate_limited_backoff":
      return gt("Waiting for rate limit backoff");
    case "starting":
      return gt("Starting agent session");
  }
}

function ProgressStatus({
  status,
  launchPhase,
  waitingForApproval = false,
}: {
  readonly status: TaskProgressStatus | null;
  readonly launchPhase?: OrchestrationV2LaunchPhase | undefined;
  readonly waitingForApproval?: boolean;
}) {
  const gt = useGT();
  const messages = useMessages();
  if (waitingForApproval) {
    return <span className="shrink-0 text-warning-foreground">{gt("Waiting for approval")}</span>;
  }
  if (launchPhase !== undefined) {
    return (
      <span
        className={cn(
          "shrink-0",
          launchPhase === "rate_limited_backoff"
            ? "text-warning-foreground"
            : launchPhase === "starting"
              ? "text-info-foreground"
              : "text-muted-foreground",
        )}
        data-launch-phase={launchPhase}
      >
        <LaunchPhaseLabel phase={launchPhase} />
      </span>
    );
  }
  return status === null ? null : (
    <span className={cn("shrink-0", status === "failed" && "text-destructive")}>
      {threadRelationshipStatusLabel(status, messages)}
    </span>
  );
}

function TaskStepIcon({ status }: { readonly status: TaskStepStatus | TaskProgressStatus }) {
  const normalized = normalizeTaskStepStatus(status);
  return (
    <svg
      aria-hidden
      data-status={normalized}
      data-task-plan-icon=""
      height="16"
      viewBox="0 0 16 16"
      width="16"
    >
      {normalized === "completed" ? (
        <>
          <circle cx="8" cy="8" fill="var(--task-plan-done-fill)" r="7" />
          <path
            d="M5.1 8.2L7.0 10.1L11.0 5.9"
            data-task-plan-check-path=""
            fill="none"
            stroke="var(--task-plan-done-check)"
            strokeLinecap="round"
            strokeLinejoin="round"
            strokeWidth="1.75"
          />
        </>
      ) : normalized === "in_progress" ? (
        <>
          <circle
            cx="8"
            cy="8"
            fill="none"
            r="6.3"
            stroke="var(--task-plan-track)"
            strokeWidth="1.6"
          />
          <circle
            cx="8"
            cy="8"
            ref={observeVisibleAnimation}
            data-task-plan-spinner-arc=""
            fill="none"
            r="6.3"
            stroke="var(--task-plan-active-arc)"
            strokeDasharray="11 29"
            strokeLinecap="round"
            strokeWidth="1.6"
          />
        </>
      ) : normalized === "stopped" ? (
        <>
          <circle cx="8" cy="8" fill="none" r="6.3" stroke="currentColor" strokeWidth="1.5" />
          <rect x="5.5" y="5.5" width="5" height="5" rx="1" fill="currentColor" />
        </>
      ) : normalized === "failed" ? (
        <>
          <circle
            cx="8"
            cy="8"
            fill="none"
            r="6.3"
            stroke="var(--task-plan-failed-stroke)"
            strokeWidth="1.5"
          />
          <path
            d="M5.75 5.75L10.25 10.25M10.25 5.75L5.75 10.25"
            fill="none"
            stroke="var(--task-plan-failed-stroke)"
            strokeLinecap="round"
            strokeWidth="1.6"
          />
        </>
      ) : (
        <circle
          cx="8"
          cy="8"
          fill="none"
          r="6.3"
          stroke="var(--task-plan-pending-stroke)"
          strokeDasharray="2.5 2.4"
          strokeLinecap="round"
          strokeWidth="1.5"
        />
      )}
    </svg>
  );
}

function ProgressMark({ status }: { readonly status: TaskProgressStatus }) {
  return <TaskStepIcon status={status} />;
}

function DelegatedProgressRow({
  leading,
  title,
  status,
  launchPhase,
  statusSuffix,
  trailingNote,
  metaNote,
  detail,
  waitingForApproval,
}: {
  readonly leading?: ReactNode;
  readonly title: ReactNode;
  readonly status: TaskProgressStatus;
  readonly launchPhase?: OrchestrationV2LaunchPhase | undefined;
  readonly statusSuffix?: ReactNode;
  readonly trailingNote?: ReactNode;
  readonly metaNote?: ReactNode;
  readonly detail: ReactNode;
  readonly waitingForApproval?: boolean;
}) {
  const gt = useGT();
  return (
    <li className="flex min-w-0 items-start gap-2">
      {leading ?? <ProgressMark status={waitingForApproval ? "waiting" : status} />}
      <div className="min-w-0 flex-1">
        <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-x-3 gap-y-0.5">
          <div className="min-w-0 text-foreground [overflow-wrap:anywhere]">{title}</div>
          <div className="flex shrink-0 flex-wrap items-baseline gap-x-1.5">
            <ProgressStatus
              status={status}
              launchPhase={launchPhase}
              waitingForApproval={waitingForApproval ?? false}
            />
            {statusSuffix ? <span className="text-muted-foreground">· {statusSuffix}</span> : null}
            {trailingNote ? (
              <span className="text-2xs text-muted-foreground">{trailingNote}</span>
            ) : null}
          </div>
        </div>
        {metaNote ? (
          <p
            className="mt-0.5 text-2xs text-muted-foreground [overflow-wrap:anywhere]"
            data-delegated-fallback-notice=""
          >
            {metaNote}
          </p>
        ) : null}
        {detail && (
          <p className="mt-0.5 line-clamp-2 [overflow-wrap:anywhere]">
            {typeof detail === "string" && containsActivityCredential(detail)
              ? gt("Sensitive activity")
              : detail}
          </p>
        )}
      </div>
    </li>
  );
}

// Select strings; status pushes replace providers even when icon fields are unchanged.
function DelegatedSubagentIcon({
  environmentId,
  providerInstanceId,
  driver,
  remote,
  status,
}: {
  readonly environmentId: EnvironmentId;
  readonly providerInstanceId: OrchestrationV2Subagent["providerInstanceId"];
  readonly driver: OrchestrationV2Subagent["driver"];
  readonly remote?: OrchestrationV2Subagent["remoteChild"];
  readonly status: TaskProgressStatus;
}) {
  const providerEnvironmentId = remote?.environmentId ?? environmentId;
  const providersAtom = serverEnvironment.providersValueAtom(providerEnvironmentId);
  const settings = useAtomValue(serverEnvironment.settingsValueAtom(providerEnvironmentId));
  const entries = (providers: ReadonlyArray<ServerProvider> | null | undefined) => {
    const derived = deriveProviderInstanceEntries(providers ?? []);
    return settings ? brandProviderInstanceEntries(derived, settings) : derived;
  };
  const providerDriver = useAtomValue(
    providersAtom,
    (providers) =>
      providers?.find((provider) => provider.instanceId === providerInstanceId)?.driver,
  );
  const displayName = useAtomValue(
    providersAtom,
    (providers) =>
      entries(providers).find((entry) => entry.instanceId === providerInstanceId)?.displayName,
  );
  const accentColor = useAtomValue(
    providersAtom,
    (providers) =>
      entries(providers).find((entry) => entry.instanceId === providerInstanceId)?.accentColor,
  );
  const acpRegistryAgentId = useAtomValue(
    providersAtom,
    (providers) =>
      entries(providers).find((entry) => entry.instanceId === providerInstanceId)
        ?.acpRegistryAgentId,
  );
  const acpRegistryIconUrl = useAtomValue(providersAtom, (providers) => {
    const entry = entries(providers).find(
      (candidate) => candidate.instanceId === providerInstanceId,
    );
    const provider = providers?.find((candidate) => candidate.instanceId === providerInstanceId);
    return entry?.acpRegistryIconUrl ?? provider?.iconUrl;
  });
  const showBadge = useAtomValue(providersAtom, (providers) => {
    const all = entries(providers);
    const entry = all.find((candidate) => candidate.instanceId === providerInstanceId);
    return entry !== undefined && shouldShowInstanceBadge(entry, all);
  });
  const anyInstanceBadge = useAtomValue(providersAtom, (providers) =>
    hasInstanceBadge(entries(providers)),
  );
  return (
    <ThreadRelationshipIcon
      driver={providerDriver ?? (remote === undefined ? driver : undefined)}
      displayName={displayName}
      accentColor={accentColor}
      acpRegistryAgentId={acpRegistryAgentId}
      acpRegistryIconUrl={acpRegistryIconUrl}
      showBadge={showBadge}
      anyInstanceBadge={anyInstanceBadge}
      status={status}
      dotBorderClassName="border-subcard"
      indicatorBackground="var(--task-plan-bg)"
      className="mt-0.5"
    />
  );
}

type OpenThread = (threadId: ThreadId, environmentId: EnvironmentId) => void;

function ChildProgress({
  group,
  environmentId,
  onOpenThread,
  modelFallbackNotice,
  toolBudgetWrapped = false,
}: {
  readonly group: MergedDelegatedSubagentGroup;
  readonly environmentId: EnvironmentId;
  readonly onOpenThread: OpenThread;
  readonly modelFallbackNotice?: string | undefined;
  readonly toolBudgetWrapped?: boolean | undefined;
}) {
  const child = group.primary;
  const gt = useGT();
  const m = useMessages();
  const childId = child.remoteChild?.threadId ?? child.childThreadId;
  const childEnvironment = child.remoteChild?.environmentId ?? environmentId;
  const childActive = isSubagentInProgress(child);
  const childProjection = useQuietThreadProjection(
    childId !== null && childActive ? scopeThreadRef(childEnvironment, childId) : null,
  )?.projection;
  const run = childProjection ? deriveThreadActivityRun(childProjection) : null;
  const providerStatus = childProjection ? deriveProviderSubagentStatus(childProjection) : null;
  const childTurnStatus = run?.status ?? providerStatus?.status;
  const childTurnCompletedAt = run?.completedAt ?? providerStatus?.completedAt ?? null;
  const status: TaskProgressStatus = !childActive
    ? isTaskInProgress(child.status)
      ? "completed"
      : child.status
    : childTurnStatus && (isTaskInProgress(childTurnStatus) || childTurnCompletedAt !== null)
      ? childTurnStatus
      : child.status;
  const waitingForApproval = childProjection
    ? derivePendingThreadRequests(childProjection).approvals.length > 0
    : false;
  const childRunRecord = run
    ? childProjection?.runs.find((entry) => entry.id === run.runId)
    : undefined;
  const launchPhase: OrchestrationV2LaunchPhase | undefined =
    childActive && isTaskInProgress(status) && !waitingForApproval
      ? (child.launchPhase ?? childRunRecord?.launchPhase)
      : undefined;
  const visibility = useClientSettings((settings) => settings.toolCallVisibility);
  const { taskProgress: progress } = useTaskProgress(
    childProjection ?? null,
    visibility,
    child.origin === "provider_native",
    run?.runId ?? null,
    status,
    null,
  );
  const step =
    !progress?.previousPlan && progress?.steps.find((entry) => entry.status === "running")?.text;
  const currentActivity =
    progress?.activity && (!progress.phase || progress.activity.status === "running") ? (
      <ActivitySummary item={progress.activity} current />
    ) : null;
  const rawTitle = group.title ?? child.title;
  const title = formatSubagentDisplayTitle(
    rawTitle && !containsActivityCredential(rawTitle) ? rawTitle : gt("Subagent"),
  );
  const safeFallbackNotice =
    modelFallbackNotice && !containsActivityCredential(modelFallbackNotice)
      ? modelFallbackNotice
      : undefined;
  const trailingNotes: string[] = [];
  if (group.quotaFallbackUsed || modelFallbackNotice !== undefined) {
    trailingNotes.push(status === "completed" ? gt("Completed via fallback") : gt("Via fallback"));
  }
  if (toolBudgetWrapped) {
    trailingNotes.push(gt("Step budget reached"));
  }
  return (
    <DelegatedProgressRow
      leading={
        <DelegatedSubagentIcon
          environmentId={environmentId}
          providerInstanceId={child.providerInstanceId}
          driver={child.driver}
          remote={child.remoteChild}
          status={waitingForApproval ? "waiting" : status}
        />
      }
      title={
        childId === null ? (
          title
        ) : (
          <InlineButton
            className="max-w-full"
            onClick={() => onOpenThread(childId, childEnvironment)}
          >
            <span className="truncate">{title}</span>
            <ArrowUpRightIcon aria-hidden className="shrink-0" />
          </InlineButton>
        )
      }
      status={status}
      launchPhase={launchPhase}
      statusSuffix={group.relayCount > 1 ? gt("{count} relays", { count: group.relayCount }) : null}
      trailingNote={trailingNotes.length > 0 ? trailingNotes.join(" · ") : null}
      metaNote={safeFallbackNotice}
      waitingForApproval={waitingForApproval}
      detail={
        isTaskInProgress(child.status) && child.connectionRetry
          ? connectionRetryLabel(child.connectionRetry, m)
          : step ||
            currentActivity ||
            child.progress ||
            (progress?.phase ? <ChildPhase phase={progress.phase} /> : null) ||
            (launchPhase ? <LaunchPhaseDetail phase={launchPhase} /> : null) ||
            (isTaskInProgress(status) ? gt("Waiting for activity") : null)
      }
    />
  );
}

function ChildPhase({ phase }: { readonly phase: NonNullable<TaskProgress["phase"]> }) {
  const gt = useGT();
  return phase === "reasoning"
    ? gt("Thinking")
    : phase === "assistant_message"
      ? gt("Writing a response")
      : gt("Waiting for activity");
}

function ExpertTitle({ title }: { readonly title: string | null }) {
  const gt = useGT();
  switch (title) {
    case "Research sources":
      return gt("Research sources");
    case "Compare sources":
      return gt("Compare sources");
    case "Analyze material":
      return gt("Analyze material");
    case "Review changes":
      return gt("Review changes");
    case "Analyze files":
      return gt("Analyze files");
    default:
      return title && !containsActivityCredential(title) ? title : gt("API delegation");
  }
}

function ActivitySummary({
  item,
  current = false,
  stepStatus,
}: {
  readonly item: Activity;
  readonly current?: boolean;
  readonly stepStatus?: TaskProgressStatus;
}) {
  const gt = useGT();
  const messages = useMessages();
  const status = taskActivityStatus(item, stepStatus);
  const running = status === "running";
  let action: string;
  switch (item.type) {
    case "command_execution": {
      const command = commandDisplayText(item.input);
      action =
        (command.length > 180 || command.includes("\n")
          ? (running && item.title) || commandProgramName(command)
          : command) || gt("Command");
      break;
    }
    case "file_change":
      action =
        status === "completed"
          ? gt("Changed {fileName}", { fileName: item.fileName })
          : gt("Edit {file}", { file: item.fileName });
      break;
    case "file_search":
      action = [status === "completed" ? gt("Searched files") : gt("Search files"), item.pattern]
        .filter(Boolean)
        .join(" · ");
      break;
    case "web_search":
      action = [gt("Web search"), item.patterns?.[0]].filter(Boolean).join(" · ");
      break;
    case "dynamic_tool": {
      const unwrapped = unwrapDynamicToolFields(item.toolName, item.input, item.title);
      const planSummary = extractTaskPlanToolSummary({
        ...item,
        toolName: unwrapped.toolName,
        input: unwrapped.input,
        title: unwrapped.title,
      });
      if (planSummary !== null) {
        action = planSummary;
        break;
      }
      const coopPresentation = resolveCoopMcpToolPresentation(unwrapped.toolName, unwrapped.input);
      const tool =
        (running
          ? (dynamicToolTitle(unwrapped.toolName, unwrapped.input, unwrapped.title) ??
            coopPresentation?.displayName ??
            unwrapped.title)
          : (coopPresentation?.displayName ??
            dynamicToolTitle(unwrapped.toolName, unwrapped.input, unwrapped.title))) ??
        (unwrapped.toolName === "expert_api_activity" ? gt("API delegation") : null) ??
        unwrapped.toolName ??
        gt("Tool");
      const { query, glob } = searchToolLabelParts(
        Predicate.isObject(unwrapped.input) ? unwrapped.input : undefined,
      );
      const subject = query ?? glob ?? collectToolFilePaths(unwrapped.input)[0];
      action =
        (unwrapped.toolName === "expert_api_activity" &&
          unwrapped.input === "tool_activity" &&
          typeof item.output === "string" &&
          running &&
          item.output) ||
        (subject && !tool.includes(subject) ? `${tool} · ${subject}` : tool);
      break;
    }
    case "subagent":
      action = (running && item.title) || gt("Subagent");
      break;
    case "compaction":
      action = gt("Context compaction");
      break;
  }
  const label =
    status === null
      ? gt("Activity")
      : current && status === "completed"
        ? gt("Last completed")
        : threadRelationshipStatusLabel(status, messages);
  return (
    <span className={cn("block truncate", status === "failed" && "text-destructive")}>
      {label} ·{" "}
      {containsActivityCredential(action)
        ? gt("Sensitive activity")
        : action.trim().slice(0, 180).split("\n", 1)[0]}
    </span>
  );
}

function toolResultText(output: unknown, singleBlock = false) {
  const jsonEnvelope = /^\s*(?:\{\s*"|\[\s*[{"])/;
  if (typeof output === "string") return jsonEnvelope.test(output) ? null : output;
  const content = Predicate.isObject(output) ? output.content : output;
  if (!Array.isArray(content) || (singleBlock && content.length !== 1)) return null;
  return content
    .flatMap((block: unknown) =>
      Predicate.isObject(block) &&
      (block.type === "text" || block.type === "inputText") &&
      typeof block.text === "string" &&
      !jsonEnvelope.test(block.text)
        ? [block.text]
        : [],
    )
    .join("\n");
}

type OutputActivity = Extract<
  Activity,
  {
    type: "file_change" | "command_execution" | "dynamic_tool" | "web_search" | "file_search";
  }
>;

function hasActivityOutput(item: Activity): item is OutputActivity {
  switch (item.type) {
    case "file_change":
    case "command_execution":
      return true;
    case "file_search":
    case "web_search":
      return Boolean(item.results?.length);
    case "dynamic_tool": {
      const effectiveToolName = unwrapDynamicToolFields(
        item.toolName,
        item.input,
        item.title,
      ).toolName;
      return (
        effectiveToolName !== "expert_context_preview" &&
        effectiveToolName !== "expert_api_activity" &&
        (item.outputOmitted === true || item.output != null)
      );
    }
    default:
      return false;
  }
}

function withholdsOutput(item: OutputActivity) {
  const credentialFile =
    /(?:^|[\s'"\\/])(?:\.env(?:\.[\w.-]+)?|id_(?:rsa|ed25519)|[^\s/\\]+\.(?:pem|p12|pfx|key))(?:$|[\s'"])/i;
  switch (item.type) {
    case "file_change":
      return credentialFile.test(item.fileName);
    case "command_execution":
      return containsActivityCredential(item.input) || credentialFile.test(item.input);
    case "dynamic_tool": {
      const effectiveInput = unwrapDynamicToolFields(item.toolName, item.input, item.title).input;
      return collectToolFilePaths(effectiveInput).some((path) => credentialFile.test(path));
    }
    default:
      return false;
  }
}

function completedResult(item: Activity) {
  if (item.status !== "completed" || !hasActivityOutput(item) || withholdsOutput(item)) return null;
  if (
    item.type === "file_change" &&
    (item.additions !== undefined || item.deletions !== undefined)
  ) {
    return containsActivityCredential(item.fileName)
      ? null
      : `${item.fileName} · +${item.additions ?? 0} −${item.deletions ?? 0}`;
  }
  if (item.type !== "command_execution" && item.type !== "dynamic_tool") return null;
  if (item.outputOmitted || (item.type === "command_execution" && commandIndicatesFailure(item)))
    return null;
  const text = item.type === "command_execution" ? item.output : toolResultText(item.output, true);
  if (!text || text.length > 140) return null;
  const line = text.trim();
  // A short line of file content is still file content. Only promote recognizable outcomes.
  const outcome =
    /\b(?:passed|succeeded|completed|verified|created|updated|removed|matches|results|no changes|up to date)\b|通过|已完成|已更新|已创建|无更改/iu;
  return outcome.test(line) && !/[\r\n\u001b<>{}@]/.test(line) && !containsActivityCredential(line)
    ? line
    : null;
}

function ActivityOutput({
  item,
  environmentId,
}: {
  readonly item: OutputActivity;
  readonly environmentId: EnvironmentId;
}) {
  const gt = useGT();
  const environmentStreamsCommands = useCommandOutputStreaming(environmentId);
  const sensitive = withholdsOutput(item);
  const stream = !sensitive && item.type === "command_execution" && environmentStreamsCommands;
  const command = useEnvironmentQuery<CommandOutputView, unknown>(
    stream
      ? orchestrationEnvironment.v2.commandOutput({
          environmentId,
          input: { threadId: item.threadId, itemId: item.id },
        })
      : null,
  );
  const fetchDetail =
    item.type === "file_change"
      ? item.diffStr === undefined && item.oldStr === undefined && item.newStr === undefined
      : !stream &&
        (item.type === "command_execution" || item.type === "dynamic_tool") &&
        item.outputOmitted === true;
  const detail = useTurnItemDetail(
    fetchDetail && !sensitive
      ? {
          environmentId,
          threadId: item.threadId,
          itemId: item.id,
          revision: turnItemDetailRevision(item),
        }
      : null,
  );
  if (sensitive) return <p>{gt("Sensitive output hidden")}</p>;
  const fetched = detail.data?.item;
  const source = fetched?.type === item.type ? fetched : item;
  let text: string | undefined | null;
  if (source.type === "file_change") {
    text =
      source.diffStr ??
      [
        source.oldStr !== undefined && `${gt("Recorded content before")}\n${source.oldStr}`,
        source.newStr !== undefined && `${gt("Recorded content after")}\n${source.newStr}`,
      ]
        .filter(Boolean)
        .join("\n");
    if (!text && (source.additions !== undefined || source.deletions !== undefined)) {
      text = `+${source.additions ?? 0} −${source.deletions ?? 0}`;
    }
  } else if (source.type === "dynamic_tool") {
    text = source.outputOmitted ? null : toolResultText(source.output);
  } else if (stream) {
    text = command.data?.output.text;
  } else {
    text = turnItemOutputText(source);
  }
  if (detail.isPending || (stream && command.data === null && !command.error))
    return <p>{gt("Loading output…")}</p>;
  if (command.error || (fetchDetail && (detail.error || fetched === null)))
    return <p>{gt("Output is no longer available.")}</p>;
  if (!text?.trim()) return <p>{gt("No text output to preview.")}</p>;
  if (containsActivityCredential(text)) return <p>{gt("Sensitive output hidden")}</p>;
  return (
    <pre className="max-h-64 overflow-auto whitespace-pre-wrap break-words font-mono text-2xs select-text">
      {text.length > 4_000 ? `${text.slice(0, 4_000)}…` : text}
    </pre>
  );
}

function StepOutputs({
  outputs,
  environmentId,
  stepStatus,
}: {
  readonly outputs: readonly OutputActivity[];
  readonly environmentId: EnvironmentId;
  readonly stepStatus: TaskProgressStatus;
}) {
  const gt = useGT();
  const [selectedId, setSelectedId] = useState(() => outputs.at(-1)?.id);
  const found = outputs.findIndex((item) => item.id === selectedId);
  const index = found === -1 ? outputs.length - 1 : found;
  const item = outputs[index];
  if (!item) return null;
  const previous = outputs[index - 1];
  const next = outputs[index + 1];
  const summary = <ActivitySummary item={item} stepStatus={stepStatus} />;
  return (
    <div className="ms-5 mt-1 space-y-1 border-s border-border ps-2">
      {outputs.length > 1 ? (
        <div className="flex min-w-0 items-center gap-2">
          <InlineButton
            aria-label={gt("Previous activity")}
            disabled={!previous}
            onClick={() => previous && setSelectedId(previous.id)}
          >
            <ChevronLeftIcon aria-hidden />
          </InlineButton>
          <span className="shrink-0">
            {index + 1}/{outputs.length}
          </span>
          <InlineButton
            aria-label={gt("Next activity")}
            disabled={!next}
            onClick={() => next && setSelectedId(next.id)}
          >
            <ChevronRightIcon aria-hidden />
          </InlineButton>
          {summary}
        </div>
      ) : (
        summary
      )}
      <ActivityOutput item={item} environmentId={environmentId} />
    </div>
  );
}

function ProgressStep({
  step,
  status,
  activities,
  environmentId,
}: {
  readonly step: TaskPlanItem;
  readonly status: TaskProgressStatus;
  readonly activities: readonly Activity[];
  readonly environmentId: EnvironmentId;
}) {
  const gt = useGT();
  const [open, setOpen] = useState(false);
  const outputs = activities.filter(hasActivityOutput);
  const latest = activities.at(-1);
  const result = latest && step.status === "completed" ? completedResult(latest) : null;
  const visualStatus =
    step.status === "in_progress" ? normalizeTaskStepStatus(status) : step.status;
  const rawSubtitle =
    step.status === "in_progress" ? (step.activeForm ?? step.detail) : step.detail;
  const trimmedSubtitle = rawSubtitle?.trim();
  const subtitle =
    trimmedSubtitle && trimmedSubtitle !== step.title.trim()
      ? containsActivityCredential(trimmedSubtitle)
        ? gt("Sensitive activity")
        : trimmedSubtitle
      : null;
  const row = (
    <>
      <TaskStepIcon status={visualStatus} />
      <span data-status={visualStatus} data-task-plan-step-title="">
        {containsActivityCredential(step.title) ? gt("Sensitive activity") : step.title}
      </span>
      <span data-task-plan-step-meta="">
        {step.status === "pending" ? gt("Not started") : <ProgressStatus status={status} />}
      </span>
    </>
  );
  return (
    <li>
      <Collapsible open={open} onOpenChange={setOpen}>
        {outputs.length ? (
          <CollapsibleTrigger className="group" data-task-plan-step-trigger="">
            {row}
            <ChevronDownIcon
              aria-hidden
              className="mt-1 size-3 shrink-0 group-data-panel-open:rotate-180"
            />
          </CollapsibleTrigger>
        ) : (
          <div className="pe-5" data-task-plan-step-row="">
            {row}
          </div>
        )}
        {subtitle && (
          <div data-task-plan-step-sub="">
            <p className="truncate" data-task-plan-step-detail="">
              {subtitle}
            </p>
          </div>
        )}
        {latest && (!open || outputs.length === 0) && (
          <div data-task-plan-step-sub="">
            {result ? (
              <p className="truncate" data-task-plan-step-detail="">
                {result}
              </p>
            ) : (
              <ActivitySummary item={latest} stepStatus={status} />
            )}
          </div>
        )}
        {outputs.length > 0 && (
          <CollapsiblePanel animate={false}>
            <StepOutputs outputs={outputs} environmentId={environmentId} stepStatus={status} />
          </CollapsiblePanel>
        )}
      </Collapsible>
    </li>
  );
}

function EarlierActivity({
  environmentId,
  work,
}: {
  readonly environmentId: EnvironmentId;
  readonly work: TaskProgressDeferredWork;
}) {
  const gt = useGT();
  const { load, loading, error } = useTaskProgressWorkHistory(environmentId, work);
  return (
    <InlineButton disabled={loading} onClick={load}>
      {error ?? (loading ? gt("Loading work history") : gt("Load earlier activity"))}
    </InlineButton>
  );
}

function TaskProgressSteps({
  planSteps,
  stepActivities,
  activeStepStatus,
  environmentId,
}: {
  readonly planSteps: readonly TaskPlanItem[];
  readonly stepActivities: TaskProgress["stepActivities"];
  readonly activeStepStatus: TaskProgressStatus;
  readonly environmentId: EnvironmentId;
}) {
  const gt = useGT();
  const renderStep = (step: TaskPlanItem) => (
    <ProgressStep
      key={step.id}
      step={step}
      status={
        step.status === "in_progress"
          ? activeStepStatus
          : step.status === "stopped"
            ? "interrupted"
            : step.status
      }
      activities={stepActivities.get(step.id) ?? []}
      environmentId={environmentId}
    />
  );
  const done = planSteps.filter((step) => step.status === "completed");
  const remaining = planSteps.filter((step) => step.status !== "completed");
  return (
    <>
      {done.length > 0 && (
        <details>
          <summary className="cursor-pointer">
            {gt("Completed steps")} · {done.length}
          </summary>
          <ol className="mt-2.5" data-task-plan-list="">
            {done.map(renderStep)}
          </ol>
        </details>
      )}
      {remaining.length > 0 && <ol data-task-plan-list="">{remaining.map(renderStep)}</ol>}
    </>
  );
}

function DelegatedTasksSection({
  subagents,
  experts,
  expertTitleCounts,
  environmentId,
  onOpenThread,
}: {
  readonly subagents: ReadonlyArray<OrchestrationV2Subagent>;
  readonly experts: TaskProgress["experts"];
  readonly expertTitleCounts: ReadonlyMap<string | null, number>;
  readonly environmentId: EnvironmentId;
  readonly onOpenThread: OpenThread;
}) {
  const gt = useGT();
  const [completedOpen, setCompletedOpen] = useState(false);
  const shells = useQuietThreadShells();
  const shellTagsByKey = new Map(
    shells.map((shell) => [`${shell.environmentId}:${shell.id}`, shell.source.tags] as const),
  );
  const groups = groupRelayDelegatedSubagents(subagents, environmentId, (childEnv, childId) =>
    shellTagsByKey.get(`${childEnv}:${childId}`),
  );
  const { active, completed, pastAttempts } = partitionDelegatedTasks(groups, experts);
  const activeCount = active.groups.length + active.experts.length;
  const completedCount = completed.groups.length + completed.experts.length;
  const attempts = pastAttempts.groups.length + pastAttempts.experts.length;
  const renderGroup = (group: MergedDelegatedSubagentGroup) => {
    let modelFallbackNotice: string | undefined;
    let toolBudgetWrapped = false;
    for (const member of group.members) {
      const memberId = member.remoteChild?.threadId ?? member.childThreadId;
      if (memberId === null) continue;
      const memberEnv = member.remoteChild?.environmentId ?? environmentId;
      const tags = shellTagsByKey.get(`${memberEnv}:${memberId}`);
      const notice = parseModelFallbackNoticeThreadTag(tags);
      if (notice !== undefined) modelFallbackNotice = notice;
      if (hasToolBudgetWrapThreadTag(tags)) toolBudgetWrapped = true;
    }
    return (
      <ChildProgress
        key={group.key}
        group={group}
        environmentId={environmentId}
        onOpenThread={onOpenThread}
        modelFallbackNotice={modelFallbackNotice}
        toolBudgetWrapped={toolBudgetWrapped}
      />
    );
  };
  const renderExpert = ({ expert, index }: (typeof active.experts)[number]) => (
    <DelegatedProgressRow
      key={expert.id}
      title={<ExpertTitle title={expert.title} />}
      status={expert.status}
      detail={[
        (expertTitleCounts.get(expert.title) ?? 0) > 1 &&
          gt("Task {number}", { number: index + 1 }),
        expert.model !== expert.title && expert.model,
        expert.activity,
      ]
        .filter(Boolean)
        .join(" · ")}
    />
  );
  return (
    <div className="space-y-1.5" data-delegated-tasks-section="">
      {activeCount > 0 && (
        <>
          <p className="font-medium text-foreground">{gt("Delegated tasks")}</p>
          <ul className="space-y-2">
            {active.groups.map(renderGroup)}
            {active.experts.map(renderExpert)}
          </ul>
        </>
      )}
      {completedCount > 0 && (
        <details
          open={completedOpen}
          onToggle={(event) => setCompletedOpen(event.currentTarget.open)}
        >
          <summary className="cursor-pointer">
            {gt("Completed delegated tasks")} · {completedCount}
          </summary>
          {completedOpen && (
            <ul className="mt-2 space-y-2">
              {completed.groups.map(renderGroup)}
              {completed.experts.map(renderExpert)}
            </ul>
          )}
        </details>
      )}
      {attempts > 0 && (
        <details>
          <summary className="cursor-pointer">
            {gt("Attempts")} · {attempts}
          </summary>
          <ul className="mt-2 space-y-2">
            {pastAttempts.groups.map(renderGroup)}
            {pastAttempts.experts.map(renderExpert)}
          </ul>
        </details>
      )}
    </div>
  );
}

function DelegatedHeaderCount({
  subagents,
  experts,
  environmentId,
}: {
  readonly subagents: ReadonlyArray<OrchestrationV2Subagent>;
  readonly experts: TaskProgress["experts"];
  readonly environmentId: EnvironmentId;
}) {
  const gt = useGT();
  const shells = useQuietThreadShells();
  const shellTagsByKey = new Map(
    shells.map((shell) => [`${shell.environmentId}:${shell.id}`, shell.source.tags] as const),
  );
  const groups = groupRelayDelegatedSubagents(subagents, environmentId, (childEnv, childId) =>
    shellTagsByKey.get(`${childEnv}:${childId}`),
  );
  const { active, completed, pastAttempts } = partitionDelegatedTasks(groups, experts);
  const completedCount = completed.groups.length + completed.experts.length;
  const totalCount =
    active.groups.length +
    active.experts.length +
    completedCount +
    pastAttempts.groups.length +
    pastAttempts.experts.length;
  if (totalCount === 0) return null;
  return (
    <span className="shrink-0" data-delegated-progress-count="">
      · {gt("Completed {completed}/{total}", { completed: completedCount, total: totalCount })}
    </span>
  );
}

export const TaskProgressCard = memo(function TaskProgressCard({
  progress,
  environmentId,
  onOpenThread,
}: {
  readonly progress: TaskProgressWithPlan;
  readonly environmentId: EnvironmentId;
  readonly onOpenThread: OpenThread;
}) {
  const gt = useGT();
  const { subagents, experts, status, waitingForApproval } = progress;
  const steps = resolveTaskPlanSteps(progress);
  const [open, setOpen] = useState(false);
  const completed = steps.filter((step) => step.status === "completed").length;
  const hasActiveSubagents = subagents.some(isSubagentInProgress);
  const effectiveStatus: TaskProgressStatus | null =
    status === "waiting" && !waitingForApproval && subagents.length > 0 && !hasActiveSubagents
      ? "completed"
      : status;
  const stoppedRun = effectiveStatus === "cancelled" || effectiveStatus === "interrupted";
  const planSteps = stoppedRun && !progress.previousPlan ? stoppedPlanSteps(steps) : steps;
  const isLiveTurn =
    !progress.previousPlan &&
    !waitingForApproval &&
    effectiveStatus !== null &&
    isTaskInProgress(effectiveStatus);
  const activeStep =
    planSteps.find((step) => step.status === "in_progress") ??
    (isLiveTurn ? planSteps.find((step) => step.status === "pending") : undefined);
  const failedStep = planSteps.find((step) => step.status === "failed");
  const stoppedStep = planSteps.find((step) => step.status === "stopped");
  const headlineStep =
    activeStep ??
    failedStep ??
    stoppedStep ??
    planSteps.find((step) => step.status === "pending") ??
    planSteps.at(-1);
  const activeStepStatus = progress.previousPlan
    ? "idle"
    : waitingForApproval
      ? "waiting"
      : effectiveStatus === "completed"
        ? hasActiveSubagents
          ? "waiting"
          : "idle"
        : (effectiveStatus ?? "pending");
  const headlineStatus = activeStep
    ? activeStepStatus
    : failedStep
      ? "failed"
      : stoppedStep
        ? "interrupted"
        : null;
  const hasDelegations = subagents.length > 0 || experts.length > 0;
  const hasDetails = planSteps.length > 0 || hasDelegations;
  const runLaunchPhase = isLiveTurn ? progress.launchPhase : undefined;
  const planStatus =
    effectiveStatus === "interrupted"
      ? "interrupted"
      : status === "completed" && !progress.previousPlan && completed < planSteps.length
        ? "incomplete"
        : null;
  const showStatus =
    waitingForApproval ||
    runLaunchPhase !== undefined ||
    (effectiveStatus !== null && effectiveStatus !== "running" && effectiveStatus !== "completed");
  if (
    !hasDetails &&
    !progress.activity &&
    !progress.phase &&
    !runLaunchPhase &&
    !waitingForApproval
  )
    return null;
  const activeExpert = experts.find((expert) => expert.id === progress.activity?.id);
  const delegation = subagents.find(isSubagentInProgress) ?? subagents[0];
  const expertTitleCounts = new Map<string | null, number>();
  for (const expert of experts) {
    expertTitleCounts.set(expert.title, (expertTitleCounts.get(expert.title) ?? 0) + 1);
  }
  const showPlanHeading = open && (headlineStep !== undefined || subagents.length > 0);
  let headline: ReactNode = showPlanHeading
    ? gt("Task progress")
    : headlineStep &&
      (containsActivityCredential(headlineStep.title)
        ? gt("Sensitive activity")
        : headlineStep.title);
  if (progress.previousPlan)
    headline = open ? (
      gt("Previous plan")
    ) : (
      <>
        {gt("Previous plan")} · {headline}
      </>
    );
  if (!headline) {
    if (activeExpert) headline = <ExpertTitle title={activeExpert.title} />;
    else if (progress.phase && progress.activity?.status !== "running")
      headline = <ChildPhase phase={progress.phase} />;
    else if (progress.activity) headline = <ActivitySummary item={progress.activity} current />;
    else if (delegation)
      headline = formatSubagentDisplayTitle(
        delegation.title && !containsActivityCredential(delegation.title)
          ? delegation.title
          : gt("Subagent"),
      );
    else if (experts[0]) headline = <ExpertTitle title={experts[0].title} />;
    else if (runLaunchPhase) headline = <LaunchPhaseDetail phase={runLaunchPhase} />;
    else headline = gt("Waiting for approval");
  }
  const header = (
    <>
      {!open && headlineStatus ? (
        <TaskStepIcon status={headlineStatus} />
      ) : (
        <ListChecksIcon aria-hidden className="size-4 shrink-0" />
      )}
      {hasDetails && !showPlanHeading && <span className="sr-only">{gt("Task progress")}</span>}
      <span className="min-w-0 truncate text-start" data-task-plan-header-title="">
        {headline}
      </span>
      {headlineStep ? (
        <span className="shrink-0">
          · {gt("Completed {completed}/{total}", { completed, total: planSteps.length })}
        </span>
      ) : subagents.length > 0 ? (
        <DelegatedHeaderCount
          subagents={subagents}
          experts={experts}
          environmentId={environmentId}
        />
      ) : null}
      {!open &&
        headlineStep &&
        delegation &&
        isSubagentInProgress(delegation) &&
        delegation.title &&
        !containsActivityCredential(delegation.title) && (
          <span className="min-w-0 truncate">{formatSubagentDisplayTitle(delegation.title)}</span>
        )}
      {planStatus && (
        <Badge size="sm" variant="warning" data-task-plan-status={planStatus}>
          {planStatus === "interrupted"
            ? gt("Interrupted", { $context: "task progress" })
            : gt("Incomplete", { $context: "task progress" })}
        </Badge>
      )}
      {planStatus === "interrupted" && !failedStep ? null : showStatus ? (
        <ProgressStatus
          status={stoppedRun && failedStep ? "failed" : effectiveStatus}
          launchPhase={runLaunchPhase}
          waitingForApproval={waitingForApproval}
        />
      ) : !open && !activeStep && headlineStatus ? (
        <ProgressStatus status={headlineStatus} />
      ) : null}
    </>
  );
  return (
    <div className="chat-content-lane pb-2" data-testid="task-progress">
      <div data-task-plan-card="">
        <Collapsible open={open} onOpenChange={setOpen}>
          {hasDetails ? (
            <CollapsibleTrigger
              className="group focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
              data-task-plan-header=""
              data-task-plan-header-trigger=""
            >
              {header}
              <ChevronDownIcon
                aria-hidden
                className="ms-auto size-3.5 shrink-0 group-data-panel-open:rotate-180"
              />
            </CollapsibleTrigger>
          ) : (
            <div data-task-plan-header="">{header}</div>
          )}
          {hasDetails && (
            <CollapsiblePanel animate={false}>
              <div className="space-y-3" data-task-plan-body="">
                {planSteps.length > 0 && progress.phase && <ChildPhase phase={progress.phase} />}
                {open && planSteps.length > 0 && (
                  <TaskProgressSteps
                    planSteps={planSteps}
                    stepActivities={progress.stepActivities}
                    activeStepStatus={activeStepStatus}
                    environmentId={environmentId}
                  />
                )}
                {progress.deferredWork?.anchors.length ? (
                  <EarlierActivity environmentId={environmentId} work={progress.deferredWork} />
                ) : null}
                {hasDelegations && (
                  <DelegatedTasksSection
                    subagents={subagents}
                    experts={experts}
                    expertTitleCounts={expertTitleCounts}
                    environmentId={environmentId}
                    onOpenThread={onOpenThread}
                  />
                )}
              </div>
            </CollapsiblePanel>
          )}
        </Collapsible>
      </div>
    </div>
  );
});
