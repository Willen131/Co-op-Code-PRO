import { createFileRoute } from "@tanstack/react-router";
import { ApiDelegationSettingsPage } from "../components/settings/ApiDelegationSettings";

export const Route = createFileRoute("/_chat/settings/api-delegation")({
  component: ApiDelegationSettingsPage,
});
