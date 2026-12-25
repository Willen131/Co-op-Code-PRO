export type TaskStepStatus = "pending" | "in_progress" | "completed" | "failed";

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
