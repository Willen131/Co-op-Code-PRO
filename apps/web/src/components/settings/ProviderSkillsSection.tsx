import type {
  EnvironmentId,
  ProviderInstanceId,
  ProviderManagedSkillRow,
} from "@coop-code/contracts";
import { useAtomValue } from "@effect/atom-react";
import { AsyncResult } from "effect/reactivity";
import { useGT, useMessages } from "gt-react";
import { useEffect, useState } from "react";

import { useStableCallback } from "../../hooks/useStableCallback";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { formatSkillUsageSummary } from "../chat/skillManager.logic";
import { FoldedSettingsSection } from "./FoldedSettingsSection";

interface ProviderSkillTarget {
  readonly environmentId: EnvironmentId;
  readonly instanceId: ProviderInstanceId;
}

export function ProviderSkillsSection({ environmentId, instanceId }: ProviderSkillTarget) {
  const gt = useGT();
  const allowed = useAtomValue(serverEnvironment.listProviderSkills.permissionAtom(environmentId));
  if (!allowed) return null;
  return (
    <FoldedSettingsSection id={`provider-instance-${instanceId}-skills`} title={gt("Skills")}>
      <ProviderSkillsCatalog environmentId={environmentId} instanceId={instanceId} />
    </FoldedSettingsSection>
  );
}

// The folded panel mounts its contents on demand. Reopening it requests fresh
// statistics for this provider instance without selecting a workspace.
function ProviderSkillsCatalog({ environmentId, instanceId }: ProviderSkillTarget) {
  const gt = useGT();
  const [rows, setRows] = useState<readonly ProviderManagedSkillRow[] | null>();
  const listSkills = useStableCallback(
    useAtomCommand(serverEnvironment.listProviderSkills, {
      reportFailure: false,
      reportDefect: false,
    }),
  );
  useEffect(() => {
    const controller = new AbortController();
    void listSkills({ environmentId, input: { instanceId } }).then(
      (result) => {
        if (!controller.signal.aborted)
          setRows(AsyncResult.isSuccess(result) ? result.value.skills : null);
      },
      () => {
        if (!controller.signal.aborted) setRows(null);
      },
    );
    return () => {
      controller.abort();
    };
  }, [environmentId, instanceId, listSkills]);

  if (rows == null) {
    return (
      <p role="status" className="px-4 py-3 text-xs text-text-muted">
        {rows === undefined ? gt("Loading skills…") : gt("Unavailable")}
      </p>
    );
  }
  return <ProviderSkillUsageList skills={rows} />;
}

export function ProviderSkillUsageList({
  skills,
}: {
  readonly skills: readonly Pick<
    ProviderManagedSkillRow,
    "key" | "name" | "displayName" | "enabled" | "usageCount" | "lastUsedAt"
  >[];
}) {
  const gt = useGT();
  const messages = useMessages();
  if (!skills.length)
    return <p className="px-4 py-3 text-xs text-text-muted">{gt("No skills configured")}</p>;
  return (
    <ul className="max-h-80 divide-y divide-hairline overflow-y-auto overscroll-contain">
      {skills.map((skill) => {
        const usage = formatSkillUsageSummary(
          { usageCount: skill.usageCount, lastUsedAt: skill.lastUsedAt, includeTime: true },
          messages,
        );
        return (
          <li
            key={skill.key}
            className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 px-4 py-2 text-xs"
          >
            <span className="min-w-0 break-words font-medium text-text-primary">
              {skill.displayName || skill.name}
              {!skill.enabled ? (
                <span className="ms-2 text-text-muted">{gt("Disabled")}</span>
              ) : null}
            </span>
            {usage.combined ? (
              <span className="text-text-muted tabular-nums">{usage.combined}</span>
            ) : null}
          </li>
        );
      })}
    </ul>
  );
}
