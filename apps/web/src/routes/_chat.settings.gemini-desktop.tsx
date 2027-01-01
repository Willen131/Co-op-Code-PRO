import { createFileRoute, redirect } from "@tanstack/react-router";

import { GeminiDesktopSettingsPage } from "../components/settings/GeminiDesktopSettings";
import { isElectron } from "../env";

export const Route = createFileRoute("/_chat/settings/gemini-desktop")({
  beforeLoad: () => {
    if (!isElectron) throw redirect({ to: "/settings/general", replace: true });
  },
  component: GeminiDesktopSettingsPage,
});
