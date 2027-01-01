import { describe, expect, it } from "vite-plus/test";

import {
  buildPendingUserInputAnswers,
  isPendingUserInputOptionSelected,
  isPendingUserInputCustomAnswerValid,
  resolvePendingUserInputAnswer,
  setPendingUserInputCustomAnswer,
  togglePendingUserInputOptionSelection,
} from "./pendingUserInput.ts";

const singleSelectQuestion = {
  id: "scope",
  header: "Scope",
  question: "What should the plan target first?",
  options: [
    { label: "Orchestration-first", description: "Focus on orchestration first" },
    { label: "Node.js", description: "Reuse TypeScript" },
  ],
  multiSelect: false,
} as const;

const nativeChoiceQuestion = {
  id: "result",
  header: "Result",
  question: "Which result should be used?",
  options: [
    { value: " first\t", label: "Result", description: "First result" },
    { value: "second", label: "Result", description: "Second result" },
  ],
  allowCustomAnswer: false,
  multiSelect: false,
} as const;

describe("resolvePendingUserInputAnswer", () => {
  const combined = {
    ...singleSelectQuestion,
    multiSelect: true,
    minSelections: 2,
    maxSelections: 2,
  };

  it("merges selections with text in either edit order and validates the distinct count", () => {
    const selected = togglePendingUserInputOptionSelection(combined, undefined, "Node.js");
    expect(resolvePendingUserInputAnswer(combined, selected)).toBeNull();
    const mixed = setPendingUserInputCustomAnswer(combined, selected, "  typed  ");
    expect(isPendingUserInputOptionSelected(combined, mixed, "Node.js")).toBe(true);
    expect(resolvePendingUserInputAnswer(combined, mixed)).toEqual(["Node.js", "typed"]);
    const extra = togglePendingUserInputOptionSelection(combined, mixed, "Orchestration-first");
    expect(extra.customAnswer).toBe("  typed  ");
    expect(buildPendingUserInputAnswers([combined], { scope: extra })).toBeNull();
    const duplicate = setPendingUserInputCustomAnswer(combined, extra, " Node.js ");
    expect(resolvePendingUserInputAnswer(combined, duplicate)).toEqual([
      "Node.js",
      "Orchestration-first",
    ]);
    const reduced = togglePendingUserInputOptionSelection(combined, extra, "Node.js");
    expect(resolvePendingUserInputAnswer(combined, reduced)).toEqual([
      "Orchestration-first",
      "typed",
    ]);
  });

  it("retains exclusive free text as a separate alternative to bounded selections", () => {
    const exclusive = { ...combined, allowCustomAnswerWithOptions: false, maxCustomLength: 2 };
    const typed = setPendingUserInputCustomAnswer(
      exclusive,
      { selectedOptionValues: ["Node.js"] },
      "🧪好",
    );
    expect(typed.selectedOptionValues).toBeUndefined();
    expect(resolvePendingUserInputAnswer(exclusive, typed)).toBe("🧪好");
    expect(resolvePendingUserInputAnswer(exclusive, { customAnswer: "too" })).toBeNull();
    const switched = togglePendingUserInputOptionSelection(exclusive, typed, "Node.js");
    expect(switched.customAnswer).toBe("");
    expect(resolvePendingUserInputAnswer(exclusive, switched)).toBeNull();
    expect(resolvePendingUserInputAnswer(exclusive, { customAnswer: "Node.js" })).toBeNull();
    expect(
      resolvePendingUserInputAnswer(
        { ...combined, allowCustomAnswer: false },
        { selectedOptionValues: ["Node.js"], customAnswer: "ignored" },
      ),
    ).toBeNull();
  });

  it("counts only real choices in a paired form and requires its primary field", () => {
    const paired = {
      ...combined,
      pairedOptions: true,
      requireOption: true,
      required: true,
      minSelections: 1,
      maxSelections: 1,
    };
    const text = { customAnswer: "explanation" };
    expect(resolvePendingUserInputAnswer(paired, text)).toBeNull();
    expect(
      resolvePendingUserInputAnswer(paired, { ...text, selectedOptionValues: ["Node.js"] }),
    ).toEqual(["Node.js", "explanation"]);
    const withOther = {
      ...paired,
      requireOption: false,
      options: [...paired.options, { label: "Other", isOther: true }],
    };
    expect(resolvePendingUserInputAnswer(withOther, text)).toEqual(["explanation"]);
    expect(resolvePendingUserInputAnswer({ ...withOther, minSelections: 2 }, text)).toBeNull();
  });

  it("accepts one free array entry per line and distinguishes optional omission from blank entries", () => {
    const free = { ...combined, options: [] };
    expect(resolvePendingUserInputAnswer(free, { customAnswer: "a\n  a  \nb\n" })).toEqual([
      "a",
      "b",
    ]);
    expect(resolvePendingUserInputAnswer(free, { customAnswer: "a\r\n   " })).toBeNull();
    expect(buildPendingUserInputAnswers([{ ...free, required: false }], {})).toEqual({ scope: [] });
    expect(
      buildPendingUserInputAnswers([{ ...singleSelectQuestion, required: false }], {}),
    ).toEqual({ scope: [] });
  });

  it("splits open schema arrays, leaving multiline notes on ordinary choices intact", () => {
    const draft = { selectedOptionValues: ["Node.js"], customAnswer: " x\r\ny\n" };
    expect(resolvePendingUserInputAnswer(combined, draft)).toEqual(["Node.js", "x\r\ny"]);
    const array = { ...combined, customValuesByLine: true, minSelections: 3, maxSelections: 3 };
    expect(resolvePendingUserInputAnswer(array, draft)).toEqual(["Node.js", "x", "y"]);
    expect(resolvePendingUserInputAnswer(array, { ...draft, customAnswer: "x\nx" })).toBeNull();
    const bounded = { ...array, minCustomLength: 2, maxCustomLength: 2 };
    expect(resolvePendingUserInputAnswer(bounded, draft)).toBeNull();
    expect(resolvePendingUserInputAnswer(bounded, { ...draft, customAnswer: "🙂a\n中文" })).toEqual(
      ["Node.js", "🙂a", "中文"],
    );
    expect(
      resolvePendingUserInputAnswer(bounded, { ...draft, customAnswer: "abc\n中文" }),
    ).toBeNull();
    expect(isPendingUserInputCustomAnswerValid(bounded, "")).toBe(true);
    expect(isPendingUserInputCustomAnswerValid(bounded, "🙂a\n中文")).toBe(true);
    expect(isPendingUserInputCustomAnswerValid(bounded, "🙂\n中文")).toBe(false);
  });

  it("matches integer and number wire formats and rejects numeric answers with attachments", () => {
    const integer = {
      id: "count",
      options: [],
      customType: "integer" as const,
      minimum: -2,
      maximum: 5,
    };
    for (const invalid of ["abc", "1.2", "2.0", "2e0", "00", "0x1", "+3", "-3", "6"]) {
      expect(resolvePendingUserInputAnswer(integer, { customAnswer: invalid }), invalid).toBeNull();
    }
    for (const valid of ["-2", "0", "5"]) {
      expect(resolvePendingUserInputAnswer(integer, { customAnswer: valid })).toBe(valid);
    }
    const number = { ...integer, customType: "number" as const };
    for (const invalid of ["NaN", "Infinity", "1e999", "1.", ".3", "5.01", "0b1"]) {
      expect(resolvePendingUserInputAnswer(number, { customAnswer: invalid }), invalid).toBeNull();
    }
    expect(resolvePendingUserInputAnswer(number, { customAnswer: " 2.5e-1 " })).toBe("2.5e-1");
    expect(resolvePendingUserInputAnswer(number, { attachmentCount: 1 })).toBeNull();
    expect(
      resolvePendingUserInputAnswer(number, { customAnswer: "2", attachmentCount: 1 }),
    ).toBeNull();
  });

  it("preserves exact editor text, including a deliberately cleared answer", () => {
    const question = { ...singleSelectQuestion, initialAnswer: "  Proposed message\n" };
    expect(resolvePendingUserInputAnswer(question, { customAnswer: question.initialAnswer })).toBe(
      question.initialAnswer,
    );
    expect(resolvePendingUserInputAnswer(question, { customAnswer: "  Edited message\n\n" })).toBe(
      "  Edited message\n\n",
    );
    expect(resolvePendingUserInputAnswer(question, { customAnswer: "" })).toBe("");
    expect(resolvePendingUserInputAnswer(question, { customAnswer: " \n" })).toBe(" \n");
    expect(
      setPendingUserInputCustomAnswer(
        question,
        { selectedOptionValues: ["Orchestration-first"] },
        "",
      ),
    ).toEqual({ customAnswer: "" });
  });

  it("prefers a custom answer over selected options", () => {
    expect(
      resolvePendingUserInputAnswer(singleSelectQuestion, {
        selectedOptionValues: ["Orchestration-first"],
        customAnswer: "Keep the existing envelope for one release",
      }),
    ).toBe("Keep the existing envelope for one release");
  });

  it("does not replace a required choice with a custom answer", () => {
    expect(
      resolvePendingUserInputAnswer(nativeChoiceQuestion, {
        selectedOptionValues: ["second"],
        customAnswer: "Use another result",
      }),
    ).toBe("second");
  });

  it("does not submit labels or unknown values when an option has a value", () => {
    expect(
      resolvePendingUserInputAnswer(nativeChoiceQuestion, {
        selectedOptionValues: ["Result", "unknown"],
      }),
    ).toBeNull();
  });

  it("matches a label only for an option without a value", () => {
    expect(
      resolvePendingUserInputAnswer(singleSelectQuestion, { selectedOptionValues: [" Node.js "] }),
    ).toBe("Node.js");
  });

  it("lets an optional text question stay blank", () => {
    const textQuestion = { id: "notes", options: [] };
    expect(resolvePendingUserInputAnswer({ ...textQuestion, required: false }, undefined)).toBe("");
    expect(
      resolvePendingUserInputAnswer({ ...textQuestion, required: false }, { customAnswer: " " }),
    ).toBe("");
    expect(resolvePendingUserInputAnswer(textQuestion, { customAnswer: " " })).toBeNull();
    expect(
      resolvePendingUserInputAnswer({ ...textQuestion, required: true }, { customAnswer: "" }),
    ).toBeNull();
  });

  it("accepts ready attachment-only answers while preserving selected options", () => {
    expect(resolvePendingUserInputAnswer(singleSelectQuestion, { attachmentCount: 1 })).toBe("");
    expect(
      buildPendingUserInputAnswers([singleSelectQuestion], { scope: { attachmentCount: 1 } }),
    ).toEqual({ scope: [] });
    expect(
      resolvePendingUserInputAnswer(singleSelectQuestion, {
        attachmentCount: 1,
        selectedOptionValues: ["Node.js"],
      }),
    ).toBe("Node.js");
    const attachedChoice = { selectedOptionValues: ["Node.js"], attachmentCount: 2 };
    expect(
      buildPendingUserInputAnswers([singleSelectQuestion], { scope: attachedChoice }),
    ).toBeNull();
    expect(buildPendingUserInputAnswers([combined], { scope: attachedChoice })).toEqual({
      scope: ["Node.js"],
    });
    expect(
      buildPendingUserInputAnswers([combined], {
        scope: { ...attachedChoice, customAnswer: "also" },
      }),
    ).toEqual({ scope: ["Node.js", "also"] });
    expect(
      buildPendingUserInputAnswers([{ ...combined, allowCustomAnswerWithOptions: false }], {
        scope: attachedChoice,
      }),
    ).toBeNull();
    expect(
      buildPendingUserInputAnswers([{ ...combined, minSelections: 1, maxSelections: 1 }], {
        scope: attachedChoice,
      }),
    ).toBeNull();
    expect(
      resolvePendingUserInputAnswer(singleSelectQuestion, {
        attachmentCount: 1,
        attachmentsBlocked: true,
      }),
    ).toBeNull();
    expect(
      resolvePendingUserInputAnswer(
        { ...singleSelectQuestion, allowCustomAnswer: false },
        { attachmentCount: 1 },
      ),
    ).toBeNull();
  });
});

describe("togglePendingUserInputOptionSelection", () => {
  it("selects and removes options with the same label independently", () => {
    const question = { ...nativeChoiceQuestion, multiSelect: true };
    const firstSelected = togglePendingUserInputOptionSelection(question, undefined, " first\t");
    const bothSelected = togglePendingUserInputOptionSelection(question, firstSelected, "second");

    expect(buildPendingUserInputAnswers([question], { result: bothSelected })).toEqual({
      result: [" first\t", "second"],
    });

    const secondSelected = togglePendingUserInputOptionSelection(
      question,
      bothSelected,
      " first\t",
    );
    expect(buildPendingUserInputAnswers([question], { result: secondSelected })).toEqual({
      result: ["second"],
    });
  });

  it("submits raw option values and leaves the draft alone for an unknown option", () => {
    const first = togglePendingUserInputOptionSelection(
      nativeChoiceQuestion,
      undefined,
      " first\t",
    );
    expect(isPendingUserInputOptionSelected(nativeChoiceQuestion, first, " first\t")).toBe(true);
    expect(isPendingUserInputOptionSelected(nativeChoiceQuestion, first, "second")).toBe(false);
    expect(buildPendingUserInputAnswers([nativeChoiceQuestion], { result: first })).toEqual({
      result: " first\t",
    });
    expect(togglePendingUserInputOptionSelection(nativeChoiceQuestion, first, "Result")).toBe(
      first,
    );
  });
});

describe("setPendingUserInputCustomAnswer", () => {
  it("rejects arbitrary text when the provider only accepts offered options", () => {
    expect(setPendingUserInputCustomAnswer(nativeChoiceQuestion, undefined, "Other")).toEqual({});
    expect(
      buildPendingUserInputAnswers([nativeChoiceQuestion], { result: { customAnswer: "Other" } }),
    ).toBeNull();
    expect(
      buildPendingUserInputAnswers([nativeChoiceQuestion], {
        result: { selectedOptionValues: ["second"], customAnswer: "stale draft" },
      }),
    ).toEqual({ result: "second" });
  });
});

const compatQuestion = {
  id: "compat",
  header: "Compat",
  question: "How strict should compatibility be?",
  options: [{ label: "Keep current envelope", description: "Preserve current wire format" }],
  multiSelect: false,
} as const;

describe("buildPendingUserInputAnswers", () => {
  it("returns a canonical answer map for complete prompts", () => {
    expect(
      buildPendingUserInputAnswers([singleSelectQuestion, compatQuestion], {
        scope: { selectedOptionValues: ["Orchestration-first"] },
        compat: { customAnswer: "Keep the current envelope for one release window" },
      }),
    ).toEqual({
      scope: "Orchestration-first",
      compat: "Keep the current envelope for one release window",
    });
  });
});

it.each([
  ["single-select", singleSelectQuestion, ["Orchestration-first"], '"Orchestration-first"'],
  [
    "multi-select",
    {
      ...singleSelectQuestion,
      multiSelect: true,
      options: [{ label: "Server" }, { label: "Web" }],
    },
    ["Server", "Web"],
    '["Server","Web"]',
  ],
])("sends a %s answer to a question with the id __proto__", (_kind, question, selected, json) => {
  const answers = buildPendingUserInputAnswers(
    [
      { ...question, id: "__proto__" },
      { ...singleSelectQuestion, id: "name" },
    ],
    {
      ["__proto__"]: { selectedOptionValues: selected },
      name: { selectedOptionValues: ["Orchestration-first"] },
    },
  );

  expect(JSON.stringify(answers)).toBe(`{"__proto__":${json},"name":"Orchestration-first"}`);
});
