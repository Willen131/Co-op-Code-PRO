import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import ChatMarkdown from "../ChatMarkdown";

it("renders a completed Mermaid fence and switches back to its source", async () => {
  const source = "flowchart LR\nA --> B";
  await using screen = await render(
    <ChatMarkdown cwd={undefined} text={`\`\`\`mermaid\n${source}\n\`\`\``} />,
  );
  await vi.waitFor(
    () => expect(screen.container.querySelector("[data-markdown-mermaid] svg path")).not.toBeNull(),
    { timeout: 10_000 },
  );
  await screen.getByRole("button", { name: "Show code" }).click();
  await expect.element(screen.getByRole("button", { name: "Show diagram" })).toBeVisible();
  expect(screen.container.querySelector("code")?.textContent).toContain(source);
});
