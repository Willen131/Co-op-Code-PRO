import { createFileRoute } from "@tanstack/react-router";
import { UsageMonitorSettingsPage } from "../components/settings/UsageMonitorSettings";

export const Route = createFileRoute("/_chat/settings/usage-monitor")({
  component: UsageMonitorSettingsPage,
});
