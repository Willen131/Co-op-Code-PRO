import {
  COOP_PROJECT_FILE_NAME,
  type EnvironmentId,
  type CoopProjectFile,
} from "@coop-code/contracts";
import { parseCoopProjectFile } from "@coop-code/shared/coopProjectFile";
import { executeAtomQuery } from "@coop-code/client-runtime/state/runtime";

import {
  getProjectFileQueryAtom,
  resolveProjectFileQueryData,
} from "~/components/files/projectFilesQueryState";
import { appAtomRegistry } from "~/rpc/atomRegistry";

export async function readCoopProjectFile(
  environmentId: EnvironmentId,
  workspaceRoot: string,
): Promise<CoopProjectFile | null> {
  const result = await executeAtomQuery(
    appAtomRegistry,
    getProjectFileQueryAtom(environmentId, workspaceRoot, COOP_PROJECT_FILE_NAME),
    { reportDefect: false, reportFailure: false },
  );
  const data = resolveProjectFileQueryData(
    environmentId,
    workspaceRoot,
    COOP_PROJECT_FILE_NAME,
    result._tag === "Success" ? result.value : null,
  );
  if (data === null || data.exists === false || data.truncated) return null;
  return parseCoopProjectFile(data.contents);
}
