import { DEFAULT_SERVER_SETTINGS } from "@coop-code/contracts";
import { useGT } from "gt-react";
import { ScopedSwitch } from "./ScopedSwitch";
import { useSettingsScope } from "./SettingsScopeContext";
import { SettingResetButton, SettingsRow } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";
import { useScopedSettings, useUpdateScopedSettings } from "./useScopedSettings";

export function AgentBrowserAccessSetting() {
  const setting = useSearchableSetting();
  const gt = useGT();
  const { scope } = useSettingsScope();
  const enabled = useScopedSettings((settings) => settings.enableAgentBrowserAccess);
  const updateSettings = useUpdateScopedSettings();
  const isProjectScope = scope.kind === "project" || scope.kind === "checkout";

  return (
    <SettingsRow
      serverScoped
      settingKeys={["enableAgentBrowserAccess"]}
      {...setting("agent-browser-access")}
      description={
        isProjectScope
          ? gt(
              "Allow agents in this project to use the shared browser. Applies when the agent session next starts.",
            )
          : gt("Allow agents to use the shared browser. Projects can override it.")
      }
      resetAction={
        enabled !== DEFAULT_SERVER_SETTINGS.enableAgentBrowserAccess ? (
          <SettingResetButton
            ariaLabel={gt("Reset default browser access to default")}
            onClick={() =>
              updateSettings({
                enableAgentBrowserAccess: DEFAULT_SERVER_SETTINGS.enableAgentBrowserAccess,
              })
            }
          />
        ) : null
      }
      control={
        <ScopedSwitch
          settingKeys={["enableAgentBrowserAccess"]}
          aria-label={gt("Agent browser access")}
          checked={enabled}
          onCheckedChange={(enabled) => updateSettings({ enableAgentBrowserAccess: enabled })}
        />
      }
    />
  );
}
