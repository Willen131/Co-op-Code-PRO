import { type EnvironmentId, type ProjectId } from "@coop-code/contracts";

import type { PullRequestListPreferences } from "./pullRequestListPreferences";

export interface PullRequestsSearch extends PullRequestListPreferences {
  readonly selectedUrl?: string;
  readonly environmentId?: EnvironmentId;
  readonly projectId?: ProjectId;
  readonly host?: string | undefined;
  readonly repository?: string;
  readonly number?: number;
  readonly selectedProjectId?: ProjectId | undefined;
  readonly selectedHost?: string | undefined;
  readonly selectedEnvironmentId?: EnvironmentId | undefined;
}
