import { EnvironmentId, RuntimeRequestId, ThreadId } from "@coop-code/contracts";
import type { ClientSettings } from "@coop-code/contracts/settings";
import {
  buildPendingUserInputAnswers,
  setPendingUserInputCustomAnswer,
  togglePendingUserInputOptionSelection,
  type PendingUserInputDraftAnswer,
} from "@coop-code/client-runtime/state/pending-user-input";
import { useEffect, useState } from "react";
import { expect, it } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { act, render } from "../../../test/render";
import { guardFormComposition } from "../../lib/formComposition";
import type { PendingUserInput } from "../../session-logic";
import { ComposerPendingUserInputPanel } from "./ComposerPendingUserInputPanel";

const threadRef = { environmentId: EnvironmentId.make("env"), threadId: ThreadId.make("thread") };
const choice = {
  id: "target",
  header: "Target",
  question: "Select targets",
  multiSelect: true,
  allowCustomAnswer: true,
  minSelections: 2,
  maxSelections: 2,
  options: [
    { label: "Alpha", value: "a", description: "" },
    { label: "Beta", value: "b", description: "" },
    { label: "Fill in", value: "other", isOther: true, description: "" },
  ],
};

const text = {
  id: "details",
  header: "Details",
  question: "Add details",
  multiSelect: false,
  options: [{ label: "Other", description: "" }],
};

function Questions({
  questions,
  sendShortcut = "enter",
}: {
  questions: PendingUserInput["questions"];
  sendShortcut?: ClientSettings["sendShortcut"];
}) {
  const [answers, setAnswers] = useState<Record<string, PendingUserInputDraftAnswer>>({});
  const [index, setIndex] = useState(0);
  const [submitted, setSubmitted] = useState("");
  const question = questions[index];
  useEffect(() => guardFormComposition(window), []);
  if (!question) throw new Error("Index left the question list");
  return (
    <>
      <ComposerPendingUserInputPanel
        pendingUserInputs={[
          {
            requestId: RuntimeRequestId.make("inline"),
            createdAt: "2026-10-31T00:00:00.000Z",
            responseCapability: "live",
            dismissible: true,
            questions,
          },
        ]}
        threadRef={threadRef}
        cwd={undefined}
        answers={answers}
        questionIndex={index}
        respondingRequestIds={[]}
        sendShortcut={sendShortcut}
        onToggleOption={(id, value) =>
          setAnswers((drafts) => ({
            ...drafts,
            [id]: togglePendingUserInputOptionSelection(question, drafts[id], value),
          }))
        }
        onChangeCustomAnswer={(id, value) =>
          setAnswers((drafts) => ({
            ...drafts,
            [id]: setPendingUserInputCustomAnswer(question, drafts[id], value),
          }))
        }
        onPrevious={() => setIndex(index - 1)}
        onAdvance={() => {
          if (index < questions.length - 1) {
            setIndex(index + 1);
            return;
          }
          setSubmitted(JSON.stringify(buildPendingUserInputAnswers(questions, answers)));
        }}
        onDismiss={() => setSubmitted("dismissed")}
      />
      <output>{submitted}</output>
    </>
  );
}

it("combines a checked choice with inline digits, validates bounds and preserves answers going back", async () => {
  await using screen = await render(<Questions questions={[choice, text]} />);
  const input = screen.getByRole("textbox");
  const alpha = screen.getByRole("button", { name: /Alpha/ });
  const beta = screen.getByRole("button", { name: /Beta/ });
  const next = screen.getByRole("button", { name: "Next" });
  expect(screen.container.textContent).not.toContain("Fill in");
  expect(screen.container.textContent).toContain("Selection range 2–2");
  await alpha.click();
  await expect.element(next).toBeDisabled();
  await userEvent.keyboard("3");
  await expect.element(input).toHaveFocus();
  await userEvent.keyboard("129{Escape}");
  await expect.element(input).toHaveValue("129");
  await expect.element(alpha).toHaveAttribute("aria-pressed", "true");
  await expect.element(next).toBeEnabled();
  await userEvent.keyboard("{Alt>}2{/Alt}{Enter}");
  await expect.element(beta).toHaveAttribute("aria-pressed", "true");
  await expect.element(input).toHaveValue("129");
  await expect.element(next).toBeDisabled();
  expect(screen.getByRole("status").element().textContent).toBe("");
  await beta.click();
  await next.click();
  await expect.element(input).toHaveFocus();
  await expect.element(screen.getByRole("button", { name: "Submit" })).toBeDisabled();
  await userEvent.keyboard("Draft");
  await screen.getByRole("button", { name: "Previous" }).click();
  await expect.element(alpha).toHaveAttribute("aria-pressed", "true");
  await expect.element(input).toHaveValue("129");
  await input.click();
  await userEvent.keyboard("{Enter}");
  await expect.element(input).toHaveFocus();
  await expect.element(input).toHaveValue("Draft");
  await userEvent.keyboard("{Enter}");
  expect(screen.getByRole("status").element().textContent).toBe(
    '{"target":["a","129"],"details":"Draft"}',
  );
});

it("handles IME confirmation, Shift+Enter and a modifier-only send from a free array field", async () => {
  const free = { ...text, multiSelect: true, options: [], minSelections: 2 };
  await using screen = await render(<Questions questions={[free]} sendShortcut="mod-enter" />);
  const input = screen.getByRole("textbox");
  const submit = screen.getByRole("button", { name: "Submit" });
  await expect.element(input).toHaveFocus();
  expect(screen.container.textContent).toContain("Enter one answer per line.");
  await userEvent.keyboard("One{Shift>}{Enter}{/Shift}");
  await expect.element(submit).toBeDisabled();
  await userEvent.keyboard("Two");
  await expect.element(submit).toBeEnabled();
  await act(() => {
    const element = input.element();
    const enter = () =>
      element.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Enter",
          bubbles: true,
          cancelable: true,
          ctrlKey: true,
        }),
      );
    element.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    enter();
    element.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "字" }));
    expect(enter()).toBe(false);
  });
  expect(screen.getByRole("status").element().textContent).toBe("");
  await userEvent.keyboard("{Enter}Three");
  await expect.element(input).toHaveValue("One\nTwo\nThree");
  expect(screen.getByRole("status").element().textContent).toBe("");
  await userEvent.keyboard("{Control>}{Enter}{/Control}");
  expect(screen.getByRole("status").element().textContent).toBe(
    '{"details":["One","Two","Three"]}',
  );
});

it("keeps exclusive free text separate and enforces its Unicode length independently of selection bounds", async () => {
  const question = { ...choice, allowCustomAnswerWithOptions: false, maxCustomLength: 2 };
  await using screen = await render(<Questions questions={[question]} />);
  const submit = screen.getByRole("button", { name: "Submit" });
  const input = screen.getByRole("textbox");
  const alpha = screen.getByRole("button", { name: /Alpha/ });
  await alpha.click();
  await expect.element(submit).toBeDisabled();
  await input.fill("🧪AB");
  await expect.element(alpha).toHaveAttribute("aria-pressed", "false");
  await expect.element(input).toHaveAttribute("aria-invalid", "true");
  await expect.element(submit).toBeDisabled();
  await input.fill("🧪A");
  await expect.element(submit).toBeEnabled();
  await submit.click();
  expect(screen.getByRole("status").element().textContent).toBe('{"target":"🧪A"}');
});

it("keeps closed questions choice-only and permits explicit dismissal", async () => {
  await using screen = await render(
    <Questions questions={[{ ...choice, allowCustomAnswer: false }]} />,
  );
  expect(screen.container.querySelector("textarea")).toBeNull();
  expect(screen.container.textContent).toContain("Choose only from the listed options.");
  await screen.getByRole("button", { name: "Skip question" }).click();
  expect(screen.getByRole("status").element().textContent).toBe("dismissed");
});

it("validates an open array per line and distinguishes item length from item count", async () => {
  const question = { ...choice, customValuesByLine: true, minCustomLength: 2, maxCustomLength: 3 };
  await using screen = await render(<Questions questions={[question]} />);
  const input = screen.getByRole("textbox");
  const submit = screen.getByRole("button", { name: "Submit" });
  expect(screen.container.textContent).toContain("Enter one answer per line.");
  expect(screen.container.textContent).toContain("Minimum length 2");
  await input.fill("A\nXYZ");
  await expect.element(input).toHaveAttribute("aria-invalid", "true");
  await expect.element(submit).toBeDisabled();
  await input.fill("AB\nXYZ");
  await expect.element(input).not.toHaveAttribute("aria-invalid");
  await submit.click();
  expect(screen.getByRole("status").element().textContent).toBe('{"target":["AB","XYZ"]}');
});

it.each(["integer", "number"] as const)("shows and enforces %s bounds", async (customType) => {
  const question = { ...text, options: [], customType, minimum: 0, maximum: 1 };
  await using screen = await render(<Questions questions={[question]} />);
  const input = screen.getByRole("textbox");
  const submit = screen.getByRole("button", { name: "Submit" });
  expect(screen.container.textContent).toContain(
    customType === "integer" ? "Enter an integer." : "Enter a number.",
  );
  expect(screen.container.textContent).toContain("Minimum value 0");
  expect(screen.container.textContent).toContain("Maximum value 1");
  await input.fill("-1");
  await expect.element(submit).toBeDisabled();
  await input.fill("2");
  await expect.element(submit).toBeDisabled();
  await input.fill("0.5");
  if (customType === "integer") {
    await expect.element(submit).toBeDisabled();
    await input.fill("1");
  }
  await expect.element(submit).toBeEnabled();
  await submit.click();
  expect(screen.getByRole("status").element().textContent).toBe(
    customType === "integer" ? '{"details":"1"}' : '{"details":"0.5"}',
  );
});
