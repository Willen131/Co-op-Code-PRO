import { click, message, renderTimeline, setup } from "./MessagesTimeline.harness";
import { expect, it } from "vite-plus/test";
import { act } from "../../../test/render";
import { collectThreadFindRanges } from "./threadFindHighlights";
import "~/index.css";

it("shows the sent async answer and reveals a folded long question for find", async () => {
  setup();
  const question = "Which color " + "fits this design ".repeat(20) + "for the banner?";
  const entry = message(
    question + "\nBlue",
    { creationSource: "server", createdBy: "user" },
    "async-answer:req",
  );
  await using screen = await renderTimeline([entry], { findExpanded: true });
  const toggle = screen.button("Show question");
  expect(toggle.textContent).toContain("Which color");
  expect(toggle.textContent?.length).toBeLessThan(80);
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  expect(screen.container.querySelector("[data-user-message-body]")?.textContent).toBe("Blue");
  const [hit] = collectThreadFindRanges(screen.container, "for the banner");
  const fold = hit?.range.startContainer.parentElement?.closest("[hidden]");
  expect(fold).toBeTruthy();
  await act(() => {
    fold?.dispatchEvent(new Event("beforematch"));
  });
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  await click(screen.button("Hide question"));
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
});
