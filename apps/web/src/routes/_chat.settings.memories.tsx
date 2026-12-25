import { createFileRoute } from "@tanstack/react-router";

import { ProjectMemoriesSettingsPanel } from "../components/settings/ProjectMemoriesSettingsPanel";

function SettingsMemoriesRoute() {
  return <ProjectMemoriesSettingsPanel />;
}

export const Route = createFileRoute("/_chat/settings/memories")({
  component: SettingsMemoriesRoute,
});
