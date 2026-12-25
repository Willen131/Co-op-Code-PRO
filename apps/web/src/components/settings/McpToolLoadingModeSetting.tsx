import {
  DEFAULT_SERVER_SETTINGS,
  MCP_TOOL_LOADING_MODES,
  type McpToolLoadingMode,
} from "@coop-code/contracts";
import { useGT } from "gt-react";

import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { SettingResetButton, SettingsRow } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";
import {
  useScopedSettings,
  useScopedSettingsMixed,
  useUpdateScopedSettings,
} from "./useScopedSettings";

export function McpToolLoadingModeSetting() {
  const setting = useSearchableSetting();
  const gt = useGT();
  const mode = useScopedSettings((settings) => settings.mcpToolLoadingMode);
  const mixed = useScopedSettingsMixed(["mcpToolLoadingMode"]);
  const updateSettings = useUpdateScopedSettings();

  const options: ReadonlyArray<{ readonly value: McpToolLoadingMode; readonly label: string }> = [
    {
      value: "smart",
      label: gt("Smart on-demand loading (recommended, saves 80%+ context)"),
    },
    {
      value: "eager",
      label: gt("Always load all tools"),
    },
  ];

  const isCustomized = mixed || mode !== DEFAULT_SERVER_SETTINGS.mcpToolLoadingMode;

  return (
    <SettingsRow
      serverScoped
      settingKeys={["mcpToolLoadingMode"]}
      mixed={mixed}
      {...setting("mcp-tool-loading-mode")}
      description={gt(
        "Control how built-in MCP extension tools are attached to agent sessions. Smart mode keeps base context lean and loads extension groups on demand.",
      )}
      resetAction={
        isCustomized ? (
          <SettingResetButton
            ariaLabel={gt("Reset built-in tool loading strategy to default")}
            onClick={() =>
              updateSettings({
                mcpToolLoadingMode: DEFAULT_SERVER_SETTINGS.mcpToolLoadingMode,
              })
            }
          />
        ) : null
      }
      control={
        <Select
          value={mixed ? null : mode}
          onValueChange={(value) => {
            const nextMode = MCP_TOOL_LOADING_MODES.find((candidate) => candidate === value);
            if (nextMode) {
              updateSettings({ mcpToolLoadingMode: nextMode });
            }
          }}
        >
          <SelectTrigger
            size="sm"
            className="w-full min-w-0 max-w-full sm:w-72"
            aria-label={gt("Built-in tool loading strategy")}
          >
            <SelectValue>
              {(value: McpToolLoadingMode | null) =>
                value === null
                  ? gt("Mixed")
                  : (options.find((option) => option.value === value)?.label ?? options[0]?.label)
              }
            </SelectValue>
          </SelectTrigger>
          <SelectPopup align="end" alignItemWithTrigger={false}>
            {options.map((option) => (
              <SelectItem key={option.value} value={option.value}>
                {option.label}
              </SelectItem>
            ))}
          </SelectPopup>
        </Select>
      }
    />
  );
}
