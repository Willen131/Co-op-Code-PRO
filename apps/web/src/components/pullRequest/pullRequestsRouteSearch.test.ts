import {
  type AnyRoute,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { describe, expect, it } from "vite-plus/test";

import { Route as PullRequestsRoute } from "../../routes/_chat.pull-requests";

async function legacyRedirect(url: string) {
  const root = createRootRoute();
  const chat: AnyRoute = createRoute({ getParentRoute: () => root, id: "_chat" });
  const pullRequests = createRoute({
    getParentRoute: () => chat,
    path: "pull-requests",
    beforeLoad: PullRequestsRoute.options.beforeLoad!,
    validateSearch: PullRequestsRoute.options.validateSearch,
  });
  const router = createRouter({
    routeTree: root.addChildren([chat.addChildren([pullRequests])]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  await router.navigate({ href: url });
  return router.state.redirect;
}

describe("legacy pull requests route", () => {
  it.each(["", "?q=4089", "?q=true", "?q=fix", "?q=%224089%22", "?author=4089", "?labels=4089"])(
    "redirects /pull-requests%s to the home route without retaining filters",
    async (search) => {
      const redirect = await legacyRedirect(`/pull-requests${search}`);
      expect(redirect?.headers.get("Location")).toBe("/");
      expect(redirect?.options.replace).toBe(true);
    },
  );
});
