import { createFileRoute } from "@tanstack/react-router";
import { CacheSettings } from "../components/settings/CacheSettings";

export const Route = createFileRoute("/_chat/settings/cache")({
  component: CacheSettings,
});
