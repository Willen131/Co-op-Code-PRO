import {
  apiDelegationTargets,
  AuthProvidersManageScope,
  MOBILE_DELEGATION_PATH,
  textGeneratorForSelection,
  type ApiDelegationSettings,
  type EnvironmentId,
  type ServerSettings,
} from "@coop-code/contracts";
import { useGT } from "gt-react";
import { useState } from "react";
import { toastManager } from "../components/ui/toast";
import { isMobileAccessView } from "../environments/primary/target";
import { serverEnvironment } from "../state/server";
import { usePrimaryEnvironmentId } from "../state/environments";
import { useEnvironmentScope, useEnvironmentSessionState } from "../state/session";
import { useAtomCommand } from "../state/use-atom-command";

export function hasEnabledDelegationTarget(settings: ServerSettings) {
  return apiDelegationTargets(settings.apiDelegation).profiles.some(
    ({ instanceId }) => textGeneratorForSelection(settings, instanceId)?.enabled,
  );
}

export function useApiDelegationSettingsUpdate(environmentId: EnvironmentId) {
  const gt = useGT();
  const hasManageScope = useEnvironmentScope(environmentId, AuthProvidersManageScope);
  const primary = usePrimaryEnvironmentId();
  const session = useEnvironmentSessionState(environmentId);
  const mobile = isMobileAccessView(session.data);
  const canManage = !mobile && hasManageScope;
  const canToggleOnPhone =
    primary === environmentId &&
    !session.hasError &&
    session.data?.authenticated === true &&
    session.data.mobileAccess === true;
  const save = useAtomCommand(serverEnvironment.updateSettings, { reportFailure: false });
  const [saving, setSaving] = useState(false);
  async function persistPatch(apiDelegation: Partial<ApiDelegationSettings>) {
    const toggle =
      canToggleOnPhone &&
      typeof apiDelegation.enabled === "boolean" &&
      Object.keys(apiDelegation).length === 1;
    if (saving || (!toggle && !canManage)) return false;
    setSaving(true);
    const operation = toggle
      ? fetch(MOBILE_DELEGATION_PATH, {
          method: "POST",
          credentials: "same-origin",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ enabled: apiDelegation.enabled }),
        }).then(
          (response) => response.ok,
          () => false,
        )
      : save({ environmentId, input: { patch: { apiDelegation } } }).then(
          (result) => result._tag === "Success",
        );
    if (await operation.finally(() => setSaving(false))) return true;
    toastManager.add({ type: "error", title: gt("Could not save API delegation settings.") });
    return false;
  }

  return {
    disabled: !canManage || saving,
    toggleDisabled: (!canManage && !canToggleOnPhone) || saving,
    mobile,
    persistPatch,
  };
}
