import { createFileRoute } from "@tanstack/react-router";
import { ChatBrowserSettings } from "../components/settings/ChatBrowserSettings";

export const Route = createFileRoute("/_chat/settings/chat-browser")({
  component: ChatBrowserSettings,
});
