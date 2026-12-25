import "~/index.css";

import { EnvironmentId, MessageId, ProviderInstanceId, ThreadId } from "@coop-code/contracts";
import { serializeAssistantCitation } from "@coop-code/shared/assistantCitations";
import { MessagesSquareIcon } from "lucide-react";
import { useState } from "react";
import { expect, it } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { formatInlineContextReference } from "~/lib/composerContextReferences";
import {
  environmentContextRecord,
  environmentContextReference,
} from "~/lib/composerContextRecords";
import {
  composerContextRecordsFromDraft,
  EMPTY_COMPOSER_CONTEXT_RECORDS,
} from "../composerContextPresentation";
import { render } from "../../../test/render";
import { CollapsedComposerPromptPreview } from "./CollapsedComposerPromptPreview";
import { FoldedMessageHeader } from "./TimelineUserMessageRow";
import { extractFoldedMessageSummary } from "./TimelineUserMessageRow.logic";

function quote(text: string, comment?: string): string {
  return serializeAssistantCitation({
    version: 1,
    environmentId: EnvironmentId.make("environment:test"),
    threadId: ThreadId.make("thread:test"),
    messageId: MessageId.make("message:assistant"),
    text,
    start: 0,
    end: text.length,
    prefix: "",
    suffix: "",
    ...(comment === undefined ? {} : { comment }),
  });
}

it("shows quotes, file mentions, context references and skills as chips", async () => {
  const buildHost = environmentContextRecord(EnvironmentId.make("environment:build"), "Build host");
  // No draft record backs this one, so the editor shows it as unresolved and so must the row.
  const terminal = formatInlineContextReference({
    kind: "terminal",
    contextId: "terminal_1",
    label: "Terminal 1",
  });
  const environment = formatInlineContextReference(environmentContextReference(buildHost));
  const prompt = `${quote("Cache the parsed config.")} vs ${quote("Retry on 503.", "Also on 429?")} in [package.json](package.json) and [file.txt](C:\\dir\\file.txt) per ${terminal} on ${environment} with $review-pr please`;

  await using screen = await render(
    <CollapsedComposerPromptPreview
      prompt={prompt}
      skills={[
        { name: "review-pr", displayName: "Review PR", path: "/skills/review-pr", enabled: true },
      ]}
      contextRecords={composerContextRecordsFromDraft({
        terminalContexts: [],
        environmentContexts: [buildHost],
      })}
      theme="light"
    />,
    // The inert preview has no router-dependent children.
    { router: false },
  );
  const { container } = screen;

  const chips = [...container.querySelectorAll('[data-slot="context-chip"]')];
  expect(chips.map((chip) => chip.textContent)).toEqual([
    "Cache the parsed config.",
    "Also on 429?",
    "package.json",
    "file.txt",
    "Terminal 1",
    "Build host",
    "Review PR",
  ]);
  expect(
    chips
      .filter((chip) => chip.getAttribute("data-state") === "unresolved")
      .map((c) => c.textContent),
  ).toEqual(["Terminal 1"]);
  expect(chips.every((chip) => chip.querySelector("svg") !== null)).toBe(true);
  expect(container.textContent).toBe(
    "Cache the parsed config. vs Also on 429? in package.json and file.txt per Terminal 1 on Build host with Review PR please",
  );
  // The row is one tap target that expands the composer, so chips stay inert.
  expect(container.querySelector("button, a, [tabindex]")).toBeNull();
});

it("leaves unknown skills as the text the user typed", async () => {
  await using screen = await render(
    <CollapsedComposerPromptPreview
      prompt="run $missing now"
      skills={[]}
      contextRecords={EMPTY_COMPOSER_CONTEXT_RECORDS}
      theme="dark"
    />,
    // The inert preview has no router-dependent children.
    { router: false },
  );
  const { container } = screen;

  expect(container.querySelector('[data-slot="context-chip"]')).toBeNull();
  expect(container.textContent).toBe("run $missing now");
});

it("shows the selected preset name without adding a focus stop", async () => {
  await using screen = await render(
    <CollapsedComposerPromptPreview
      prompt="run preset:review with $missing and *unknown now"
      presets={[
        {
          id: "review",
          name: "Code Review",
          modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "test" },
          readOnly: true,
          maxContextTokens: null,
          maxTurnsFallback: 15,
          instructions: "",
        },
      ]}
      skills={[]}
      contextRecords={EMPTY_COMPOSER_CONTEXT_RECORDS}
      theme="dark"
    />,
    // The inert preview has no router-dependent children.
    { router: false },
  );
  const { container } = screen;

  expect(container.querySelectorAll('[data-slot="context-chip"]')).toHaveLength(1);
  expect(container.querySelector('[data-slot="context-chip"]')?.textContent).toBe("*Code Review");
  expect(container.textContent).toBe("run *Code Review with $missing and *unknown now");
  expect(container.querySelector("button, a, [tabindex]")).toBeNull();
});

it("renders nothing when expanded is true so collapsed preview cannot bleed below the header", async () => {
  await using screen = await render(
    <CollapsedComposerPromptPreview
      prompt="run preset:review with details"
      presets={[
        {
          id: "review",
          name: "Code Review",
          modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "test" },
          readOnly: true,
          maxContextTokens: null,
          maxTurnsFallback: 15,
          instructions: "",
        },
      ]}
      skills={[]}
      contextRecords={EMPTY_COMPOSER_CONTEXT_RECORDS}
      theme="dark"
      expanded
    />,
    // The inert preview has no router-dependent children.
    { router: false },
  );
  const { container } = screen;

  expect(container.childNodes).toHaveLength(0);
  expect(container.textContent).toBe("");
  expect(container.querySelector('[data-slot="context-chip"]')).toBeNull();
});

function FoldedBubbleHarness(props: { label: string; text: string }) {
  const [expanded, setExpanded] = useState(false);
  const summary = extractFoldedMessageSummary(props.text);
  return (
    <div data-user-message-bubble="">
      <FoldedMessageHeader
        icon={MessagesSquareIcon}
        label={props.label}
        summary={summary}
        expanded={expanded}
        onToggle={() => setExpanded((value) => !value)}
      />
      {expanded ? <div data-testid="folded-body">{props.text}</div> : null}
    </div>
  );
}

it("hides the header summary when FoldedMessageHeader expands and restores it on collapse", async () => {
  const taskLine = "Inspect auth middleware in apps/server";
  const prompt = `You are a security auditor.\n\nActivate and follow these skills: \`security-check\`.\n\n${taskLine}`;

  await using screen = await render(<FoldedBubbleHarness label="Security Audit" text={prompt} />, {
    // FoldedMessageHeader has no router-dependent children.
    router: false,
  });

  const toggle = screen.getByRole("button");
  const buttonEl = toggle.element() as HTMLButtonElement;
  expect(buttonEl.getAttribute("aria-expanded")).toBe("false");
  expect(buttonEl.textContent).toContain("Security Audit");
  expect(buttonEl.textContent).toContain(taskLine);
  expect(buttonEl.textContent).not.toContain("You are a security auditor.");
  expect(buttonEl.querySelectorAll('[data-folded-header-summary="true"]')).toHaveLength(1);
  expect(buttonEl.querySelectorAll("svg")).toHaveLength(2);
  expect(screen.container.querySelector('[data-testid="folded-body"]')).toBeNull();

  await userEvent.click(toggle);
  expect(buttonEl.getAttribute("aria-expanded")).toBe("true");
  expect(buttonEl.textContent).toContain("Security Audit");
  expect(buttonEl.textContent).not.toContain(taskLine);
  expect(buttonEl.querySelectorAll('[data-folded-header-summary="true"]')).toHaveLength(0);
  const bodyEl = screen.container.querySelector('[data-testid="folded-body"]');
  expect(bodyEl?.textContent).toBe(prompt);
  // Task line renders once in the expanded body and is not duplicated in the header.
  expect(screen.container.textContent?.split(taskLine).length).toBe(2);

  await userEvent.click(toggle);
  expect(buttonEl.getAttribute("aria-expanded")).toBe("false");
  expect(buttonEl.textContent).toContain(taskLine);
  expect(buttonEl.querySelectorAll('[data-folded-header-summary="true"]')).toHaveLength(1);
  expect(screen.container.querySelector('[data-testid="folded-body"]')).toBeNull();
});
