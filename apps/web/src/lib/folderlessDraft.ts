import { scopeProjectRef } from "@coop-code/client-runtime/environment";
import { ProjectId, type EnvironmentId } from "@coop-code/contracts";

// The composer needs a stable client-side key before it has a server project.
export const FOLDERLESS_DRAFT_PROJECT_ID = ProjectId.make("coop:folderless-draft");

export const folderlessDraftProjectRef = (environmentId: EnvironmentId) =>
  scopeProjectRef(environmentId, FOLDERLESS_DRAFT_PROJECT_ID);
