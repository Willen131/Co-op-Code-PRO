import {
  COOP_PROJECT_FILE_NAME,
  type EnvironmentId,
  type CoopProjectFile,
  type CoopProjectFileScript,
} from "@coop-code/contracts";
import { parseCoopProjectFile } from "@coop-code/shared/coopProjectFile";

import { useProjectFileQuery } from "~/components/files/projectFilesQueryState";

const NO_SCRIPTS: ReadonlyArray<CoopProjectFileScript> = [];

export interface CoopProjectFileState {
  status: "loading" | "missing" | "invalid" | "valid";
  file: CoopProjectFile | null;
  scripts: ReadonlyArray<CoopProjectFileScript>;
}

export function useCoopProjectFileState(
  environmentId: EnvironmentId,
  cwd: string | null,
): CoopProjectFileState {
  const query = useProjectFileQuery(environmentId, cwd ?? "", COOP_PROJECT_FILE_NAME, cwd !== null);
  const contents = query.data && !query.data.truncated ? query.data.contents : null;
  const isPending = query.isPending;
  if (contents === null) {
    return {
      status: isPending ? "loading" : "missing",
      file: null,
      scripts: NO_SCRIPTS,
    } as const;
  }
  const file = parseCoopProjectFile(contents);
  if (file === null) {
    return { status: "invalid", file: null, scripts: NO_SCRIPTS } as const;
  }
  return { status: "valid", file, scripts: file.scripts ?? NO_SCRIPTS } as const;
}

export function useCoopProjectFileScripts(
  environmentId: EnvironmentId,
  cwd: string | null,
): ReadonlyArray<CoopProjectFileScript> {
  return useCoopProjectFileState(environmentId, cwd).scripts;
}
