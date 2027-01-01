import { createFileRoute } from "@tanstack/react-router";

import { PresetsSettingsPanel } from "../components/settings/PresetsSettingsPanel";

function SettingsPresetsRoute() {
  return <PresetsSettingsPanel />;
}

export const Route = createFileRoute("/_chat/settings/presets")({
  component: SettingsPresetsRoute,
});
