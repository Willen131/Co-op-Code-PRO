import { expect, it } from "vite-plus/test";
import { click, renderTimeline, work } from "./MessagesTimeline.harness";

it("keeps choices and custom answers distinct in expanded question history", async () => {
  const answers = ["alpha", "beta", "east, west\nand north"];
  await using screen = await renderTimeline([
    work("combined-history", {
      label: "Input requested",
      tone: "tool",
      itemType: "user_input_request",
      questionAnswer: {
        requestId: "question-history",
        questionTextById: { targets: "Where?" },
        answers: { targets: answers },
        attachmentsByQuestionId: {},
      },
    }),
  ]);
  const label = "Where?: alpha, beta, east, west and north";
  await click(screen.button(label));
  await expect.element(screen.getByRole("list")).toBeVisible();
  const entries = screen.container.querySelectorAll("li");
  expect(Array.from(entries, (entry) => entry.textContent)).toEqual(answers);
  await click(screen.button(label));
  expect(screen.container.querySelectorAll("li")).toHaveLength(0);
});

it("expands history when provider ids name inherited properties absent from the other records", async () => {
  await using screen = await renderTimeline([
    work("own-answers", {
      label: "Input requested",
      tone: "tool",
      itemType: "user_input_request",
      questionAnswer: {
        requestId: "special-ids",
        questionTextById: { toString: "Where?" },
        answers: { ["__proto__"]: ["north", "south"], constructor: "line two" },
        attachmentsByQuestionId: {},
      },
    }),
  ]);
  await click(screen.button("Where?: north, south · line two"));
  await expect.element(screen.getByRole("list")).toBeVisible();
  expect(Array.from(screen.container.querySelectorAll("li"), (entry) => entry.textContent)).toEqual(
    ["north", "south"],
  );
  await expect.element(screen.getByText("line two", { exact: true })).toBeVisible();
  expect(screen.container.querySelectorAll("a")).toHaveLength(0);
});
