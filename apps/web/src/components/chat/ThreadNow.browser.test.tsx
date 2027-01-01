import "~/index.css";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { ThreadNow } from "./ThreadNow";

it("renders the thread sync error with a retry action instead of the passive syncing line", async () => {
  const onRetrySync = vi.fn();
  await using screen = await render(
    <ThreadNow
      attention={null}
      work={null}
      syncPhase="syncing"
      syncError="Could not synchronize the thread."
      onRetrySync={onRetrySync}
      goal={null}
    />,
  );

  const alert = screen.getByRole("alert");
  await expect.element(alert).toBeVisible();
  await expect
    .element(alert.getByText("Could not synchronize the thread.", { exact: true }))
    .toBeVisible();
  await expect.element(page.getByText("Syncing messages...")).not.toBeInTheDocument();

  await screen.getByRole("button", { name: "Retry", exact: true }).click();
  expect(onRetrySync).toHaveBeenCalledTimes(1);

  await screen.rerender(
    <ThreadNow
      attention={null}
      work={null}
      syncPhase="syncing"
      syncError={null}
      onRetrySync={onRetrySync}
      goal={null}
    />,
  );

  await expect.element(screen.getByRole("status")).toHaveTextContent("Syncing messages...");
  await expect.element(page.getByRole("alert")).not.toBeInTheDocument();
});
