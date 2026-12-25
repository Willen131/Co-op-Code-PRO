import { createFileRoute, redirect } from "@tanstack/react-router";
import type { PullRequestsSearch } from "../components/pullRequest/usePullRequestListView";

export const Route = createFileRoute("/_chat/pull-requests")({
  validateSearch: (): PullRequestsSearch => ({ involvement: "all", state: "open" }),
  beforeLoad: () => {
    throw redirect({ to: "/", replace: true });
  },
});
