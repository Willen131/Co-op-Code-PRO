/** The question fields answer handling reads. Web and mobile question types both fit it. */
export interface PendingUserInputQuestion {
  readonly id: string;
  readonly options: ReadonlyArray<{
    readonly label: string;
    readonly value?: string | undefined;
    readonly isOther?: boolean | undefined;
    readonly preview?: string | undefined;
  }>;
  readonly multiSelect?: boolean | undefined;
  readonly allowCustomAnswer?: boolean | undefined;
  readonly allowCustomAnswerWithOptions?: boolean | undefined;
  readonly minSelections?: number | undefined;
  readonly maxSelections?: number | undefined;
  readonly customValuesByLine?: boolean | undefined;
  readonly customType?: "integer" | "number" | undefined;
  readonly minimum?: number | undefined;
  readonly maximum?: number | undefined;
  readonly minCustomLength?: number | undefined;
  readonly maxCustomLength?: number | undefined;
  readonly pairedOptions?: boolean | undefined;
  readonly requireOption?: boolean | undefined;
  readonly initialAnswer?: string | undefined;
  readonly initialAnswers?: ReadonlyArray<string> | undefined;
  readonly required?: boolean | undefined;
}

export interface PendingUserInputDraftAnswer {
  readonly selectedOptionValues?: ReadonlyArray<string>;
  readonly customAnswer?: string;
  readonly attachmentCount?: number;
  readonly attachmentsBlocked?: boolean;
}

export type PendingUserInputAnswer = string | ReadonlyArray<string>;

export function canCombinePendingUserInputAnswers(question: PendingUserInputQuestion): boolean {
  return (
    Boolean(question.multiSelect) &&
    question.allowCustomAnswer !== false &&
    question.allowCustomAnswerWithOptions !== false
  );
}

function normalizeDraftAnswer(value: string | undefined): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

// Provider option values stay exact, including whitespace. Only options without a value match by label.
function resolvePendingUserInputOptionValue(
  question: PendingUserInputQuestion,
  value: string,
): string | null {
  const label = value.trim();
  if (label.length === 0) return null;
  let matchedLabel = false;
  for (const option of question.options) {
    if (option.isOther && question.allowCustomAnswer !== false && !option.preview?.trim()) continue;
    if (option.value === value) return value;
    if (option.value === undefined && option.label.trim() === label) matchedLabel = true;
  }
  return matchedLabel ? label : null;
}

/** The draft's selections that name an offered option, deduplicated, in selection order. */
export function normalizeSelectedOptionValues(
  question: PendingUserInputQuestion,
  value: ReadonlyArray<string> | undefined,
): ReadonlyArray<string> {
  if (!Array.isArray(value)) {
    return [];
  }

  return Array.from(
    new Set(
      value
        .map((entry) => resolvePendingUserInputOptionValue(question, entry))
        .filter((entry): entry is string => entry !== null),
    ),
  );
}

function withinSelectionBounds(question: PendingUserInputQuestion, count: number): boolean {
  return count >= (question.minSelections ?? 0) && count <= (question.maxSelections ?? Infinity);
}

export function initialCustomValues(question: PendingUserInputQuestion): ReadonlyArray<string> {
  return (question.initialAnswers ?? []).filter(
    (value) =>
      value.trim() &&
      resolvePendingUserInputOptionValue(question, value) === null &&
      !question.options.some(
        (option) => option.isOther && (option.value ?? option.label) === value,
      ),
  );
}

function customValues(question: PendingUserInputQuestion, text: string): ReadonlyArray<string> {
  const trimmed = text.trim();
  if (!trimmed) return [];
  if (!canCombinePendingUserInputAnswers(question)) {
    return [question.initialAnswer !== undefined && !question.multiSelect ? text : trimmed];
  }
  if (!question.customValuesByLine && question.options.length > 0) return [trimmed];
  // A provider default may itself contain a newline. Keep its original boundaries
  // until the user actually edits the text.
  if (question.initialAnswers) {
    const seeded = initialCustomValues(question);
    if (seeded.join("\n") === text) return seeded;
  }
  return trimmed
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function validCustomValue(question: PendingUserInputQuestion, text: string): boolean {
  if (question.minCustomLength !== undefined || question.maxCustomLength !== undefined) {
    const count = Array.from(text).length;
    if (count < (question.minCustomLength ?? 0) || count > (question.maxCustomLength ?? Infinity))
      return false;
  }
  // Patterns supplied by the provider are evaluated only by the bounded Rust regex engine.
  if (!question.customType) return true;
  const raw = text.trim();
  if (question.customType === "integer") {
    if (!/^-?(?:0|[1-9]\d{0,19})$/.test(raw) || raw === "-0") return false;
    const integer = BigInt(raw);
    if (integer < -9223372036854775808n || integer > 18446744073709551615n) return false;
  } else if (!/^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/.test(raw)) return false;
  const value = Number(raw);
  return (
    Number.isFinite(value) &&
    value >= (question.minimum ?? -Infinity) &&
    value <= (question.maximum ?? Infinity)
  );
}

export function isPendingUserInputCustomAnswerValid(
  question: PendingUserInputQuestion,
  text: string,
): boolean {
  return customValues(question, text).every(
    (value) =>
      resolvePendingUserInputOptionValue(question, value) !== null ||
      validCustomValue(question, value),
  );
}

// A paired "other" property travels separately on the wire. Its text never
// consumes an enum slot, except when a required enum must receive its sentinel.
function acceptsValues(
  question: PendingUserInputQuestion,
  values: ReadonlyArray<string>,
  hasAttachments: boolean,
): boolean {
  if (!question.multiSelect && values.length > 1) return false;
  if (hasAttachments && (question.allowCustomAnswer === false || question.customType)) return false;
  if (
    !hasAttachments &&
    question.minCustomLength === undefined &&
    question.maxCustomLength === undefined &&
    !question.customType &&
    !question.requireOption &&
    !question.pairedOptions &&
    question.allowCustomAnswerWithOptions !== false
  )
    return withinSelectionBounds(question, values.length);
  const custom = values.filter(
    (value) => resolvePendingUserInputOptionValue(question, value) === null,
  );
  const selectedCount = values.length - custom.length;
  // The server appends uploaded references to the last free answer, or makes a single new one.
  const customCount = hasAttachments && !custom.length ? 1 : custom.length;
  if (selectedCount > 0 && customCount > 0 && !canCombinePendingUserInputAnswers(question)) {
    return false;
  }
  if (!custom.every((value) => validCustomValue(question, value))) return false;
  if (question.requireOption && selectedCount === 0) return false;
  if (question.pairedOptions) {
    if (customCount > 1) return false;
    if (selectedCount > 0) return withinSelectionBounds(question, selectedCount);
    return (
      question.required === false ||
      (question.options.some((option) => option.isOther) && withinSelectionBounds(question, 1))
    );
  }
  if (question.allowCustomAnswerWithOptions === false && customCount > 0) {
    return selectedCount === 0 && customCount === 1;
  }
  return withinSelectionBounds(question, selectedCount + customCount);
}

/** A draft can still display an exclusive selection while a conflicting attachment is removed. */
export function resolvePendingUserInputAnswer(
  question: PendingUserInputQuestion,
  draft: PendingUserInputDraftAnswer | undefined,
  mode: "draft" | "submit" = "draft",
): PendingUserInputAnswer | null {
  if (draft?.attachmentsBlocked) return null;
  const hasAttachments = (draft?.attachmentCount ?? 0) > 0;
  const combine = canCombinePendingUserInputAnswers(question);
  const editable = question.initialAnswer !== undefined && !question.multiSelect;
  const text = question.allowCustomAnswer === false ? undefined : draft?.customAnswer;
  const free = text ? customValues(question, text) : [];
  const selected = normalizeSelectedOptionValues(question, draft?.selectedOptionValues);
  if (free[0] && !combine) {
    return acceptsValues(question, free, hasAttachments) ? free[0] : null;
  }
  const values = free.length ? Array.from(new Set([...selected, ...free])) : selected;
  if (values.length > 0) {
    const includeAttachments =
      hasAttachments && (mode === "submit" || Boolean(question.multiSelect));
    if (!acceptsValues(question, values, includeAttachments)) return null;
    return question.multiSelect ? values : (values[0] ?? null);
  }
  if (hasAttachments) return acceptsValues(question, [], true) ? "" : null;
  if (question.required === false) return question.multiSelect ? [] : "";
  if (question.requireOption || !withinSelectionBounds(question, 0)) return null;
  if (editable && question.required !== true && text !== undefined) return text;
  return null;
}

export function setPendingUserInputCustomAnswer(
  question: PendingUserInputQuestion,
  draft: PendingUserInputDraftAnswer | undefined,
  customAnswer: string,
): PendingUserInputDraftAnswer {
  if (question.allowCustomAnswer === false) {
    return draft ?? {};
  }

  const selectedOptionValues =
    !canCombinePendingUserInputAnswers(question) &&
    (question.initialAnswer !== undefined || customAnswer.trim().length > 0)
      ? undefined
      : normalizeSelectedOptionValues(question, draft?.selectedOptionValues);
  return {
    customAnswer,
    ...(selectedOptionValues && selectedOptionValues.length > 0 ? { selectedOptionValues } : {}),
  };
}

export function isPendingUserInputOptionSelected(
  question: PendingUserInputQuestion,
  draft: PendingUserInputDraftAnswer | undefined,
  optionValue: string,
): boolean {
  if (
    !canCombinePendingUserInputAnswers(question) &&
    question.allowCustomAnswer !== false &&
    normalizeDraftAnswer(draft?.customAnswer)
  ) {
    return false;
  }

  const resolvedOptionValue = resolvePendingUserInputOptionValue(question, optionValue);
  return (
    resolvedOptionValue !== null &&
    normalizeSelectedOptionValues(question, draft?.selectedOptionValues).includes(
      resolvedOptionValue,
    )
  );
}

/** Toggles an offered option. An unknown option returns the same draft. */
export function togglePendingUserInputOptionSelection(
  question: PendingUserInputQuestion,
  draft: PendingUserInputDraftAnswer | undefined,
  optionValue: string,
): PendingUserInputDraftAnswer {
  const resolvedOptionValue = resolvePendingUserInputOptionValue(question, optionValue);
  if (resolvedOptionValue === null) {
    return draft ?? {};
  }

  if (question.multiSelect) {
    const selectedOptionValues = normalizeSelectedOptionValues(
      question,
      draft?.selectedOptionValues,
    );
    const nextSelectedOptionValues = selectedOptionValues.includes(resolvedOptionValue)
      ? selectedOptionValues.filter((value) => value !== resolvedOptionValue)
      : [...selectedOptionValues, resolvedOptionValue];

    return {
      customAnswer: canCombinePendingUserInputAnswers(question) ? (draft?.customAnswer ?? "") : "",
      ...(nextSelectedOptionValues.length > 0
        ? { selectedOptionValues: nextSelectedOptionValues }
        : {}),
    };
  }

  return {
    customAnswer: "",
    selectedOptionValues: [resolvedOptionValue],
  };
}

/** Every question's answer keyed by question id, or null while any is unanswered. */
export function buildPendingUserInputAnswers(
  questions: ReadonlyArray<PendingUserInputQuestion>,
  draftAnswers: Record<string, PendingUserInputDraftAnswer>,
): Record<string, PendingUserInputAnswer> | null {
  const entries: Array<[string, PendingUserInputAnswer]> = [];

  for (const question of questions) {
    const answer = resolvePendingUserInputAnswer(question, draftAnswers[question.id], "submit");
    if (answer === null) {
      return null;
    }
    const omitted =
      typeof answer === "string" &&
      !answer.trim() &&
      (question.required === false || (draftAnswers[question.id]?.attachmentCount ?? 0) > 0);
    entries.push([question.id, omitted ? [] : answer]);
  }

  return Object.fromEntries(entries);
}
