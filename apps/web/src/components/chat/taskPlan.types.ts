import type { PlanStepStatus } from "@coop-code/shared/planToolNormalizer";

export type TaskStepStatus = PlanStepStatus;

export interface TaskPlanItem {
  readonly id: string;
  readonly title: string;
  readonly detail?: string;
  readonly activeForm?: string;
  readonly status: TaskStepStatus;
}

export interface TaskPlanState {
  readonly steps: readonly TaskPlanItem[];
  readonly updatedAt?: number;
}
