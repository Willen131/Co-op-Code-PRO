import { createFileRoute } from "@tanstack/react-router";
import { MobileAccessSettingsPage } from "../components/settings/MobileAccessSettings";

export const Route = createFileRoute("/_chat/settings/mobile-access")({
  component: MobileAccessSettingsPage,
});
