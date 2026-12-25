import type { AgentPreset } from "@coop-code/contracts";

export interface NaturalLanguagePresetMatch {
  readonly presetName: string;
  readonly candidates: ReadonlyArray<AgentPreset>;
  readonly stripEnd: number;
}

interface PresetNameGroup {
  readonly displayName: string;
  readonly lowerName: string;
  readonly presets: AgentPreset[];
}

const QUOTE_PAIRS: Readonly<Record<string, string>> = {
  "「": "」",
  "『": "』",
  "“": "”",
  '"': '"',
  "'": "'",
};
const LEADING_CODE_OR_QUOTE_REGEX = /^(?:```|~~~|`|>)/;
const FORBIDDEN_LEADING_PREFIX_REGEX =
  /^(?:不要再|不要|别再|先不要|先别|暂不|暂时不要|暂时不|不用|不需要|不需|不必|请勿|切勿|勿|无需|严禁|禁止|取消|停止|如果|假如|要是|倘若|万一|假设|若是|只要|除非|为什么|为何|为啥|怎么|如何|怎样|是不是|是否|能不能|能否|可不可以|可以吗|好不好|行不行|请问|想问|问一下|问下)/;
const POLITE_PREFIX_STEP_REGEX = /^(?:请(?:帮我|帮忙|你)?|麻烦(?:帮我|帮忙|你)?|帮我|帮忙)[ \t]*/;
const USE_VERB_REGEX = /^(?:使用|调用|启用|运行|用)[ \t]*/;
const LET_VERB_REGEX = /^让[ \t]*/;
const KEYWORD_SUFFIX_REGEX = /^(?:预设|模板)/;
const RIGHT_BOUNDARY_PUNCT_REGEX = /^[,，.。:：;；!！?？、\n\r]/;
const DELEGATION_ACTION_CONNECTOR_REGEX =
  /^(?:帮我|帮忙|替我|给我|为我|执行|检查|审查|分析|排查|运行|处理|验证|扫描|总结|生成|修复|看一下|看看|看下|核对|评估|审计|重构|编写|梳理|诊断|测试|复查|巡检|体检|来|去|跑|写|做|查|找)/;
const ASCII_ACTION_CONNECTOR_REGEX =
  /^(?:review|check|audit|analy[sz]e|inspect|scan|run|fix|verify|summarize)(?![A-Za-z0-9_])/i;
const FILLER_BRIDGE_REGEX =
  /^(?:来|去)(?=$|[\s,，:：、]|帮我|帮忙|替我|给我|为我|执行|检查|审查|分析|排查|运行|跑|处理|验证|扫描|总结|生成|修复|看|核对|评估|审计|重构|编写|写|做|查|找|梳理|诊断|测试|复查|巡检|体检)/;
const ASCII_WORD_CHAR_REGEX = /[A-Za-z0-9_]/;
const INQUIRY_REMAINDER_PREFIX_REGEX =
  /^(?:会不会|会|能否|能不能|能|可不可以|可以吗|可以|是不是|是否|好用|好不好|怎么样|怎样|靠谱|行不行|行吗|合适吗|安全吗|支持吗|怎么用|如何用|怎么配置|如何工作|为什么|为何|为啥)/;
const COMPARISON_REMAINDER_REGEX =
  /^(?:好?还是|(?:和|与|跟|对比|相比|比)[^\n]{0,40}(?:区别|不同|差异|哪个|哪一个|谁更|更好|好[?？]?$|吗[?？]?$))/;
const CLAUSE_INQUIRY_OR_COMPARISON_REGEX =
  /(?:好还是|还是用|有什么区别|有何区别|哪个更好|哪一个更好|(?:会|能|可以|是否)[^\n]{0,20}吗[?？]?$)/;

function stripMarkdownCode(text: string): string {
  return text.replace(/```[\s\S]*?(?:```|$)|~~~[\s\S]*?(?:~~~|$)|`[^`\n]*`/g, " ");
}

function isPresetInquiryOrComparison(rawRemainder: string): boolean {
  const cleaned = stripMarkdownCode(rawRemainder).replace(/^[,，:：;；\s]+/, "");
  if (!cleaned) return false;
  if (INQUIRY_REMAINDER_PREFIX_REGEX.test(cleaned) || COMPARISON_REMAINDER_REGEX.test(cleaned)) {
    return true;
  }
  const firstClause = cleaned.split(/\r?\n/, 1)[0]?.trim() ?? "";
  return CLAUSE_INQUIRY_OR_COMPARISON_REGEX.test(firstClause);
}

function groupPresetsByName(presets: ReadonlyArray<AgentPreset>): {
  readonly byLowerName: Map<string, PresetNameGroup>;
  readonly sortedByLengthDesc: ReadonlyArray<PresetNameGroup>;
} {
  const byLowerName = new Map<string, PresetNameGroup>();
  for (const preset of presets) {
    const trimmed = preset.name.trim();
    if (!trimmed) continue;
    const lowerName = trimmed.toLowerCase();
    const existing = byLowerName.get(lowerName);
    if (existing) {
      existing.presets.push(preset);
    } else {
      byLowerName.set(lowerName, { displayName: trimmed, lowerName, presets: [preset] });
    }
  }
  const sortedByLengthDesc = Array.from(byLowerName.values()).toSorted(
    (left, right) => right.displayName.length - left.displayName.length,
  );
  return { byLowerName, sortedByLengthDesc };
}

function matchesDelegationAction(text: string, allowAscii: boolean): boolean {
  if (DELEGATION_ACTION_CONNECTOR_REGEX.test(text)) return true;
  return allowAscii && ASCII_ACTION_CONNECTOR_REGEX.test(text);
}

function computeStripEnd(prompt: string, afterSuffixIdx: number): number {
  let cursor = afterSuffixIdx;
  const advanceSpaces = () => {
    while (cursor < prompt.length && (prompt[cursor] === " " || prompt[cursor] === "\t")) {
      cursor += 1;
    }
  };
  advanceSpaces();
  const punctMatch = /^[,，:：、]+[ \t]*/.exec(prompt.slice(cursor));
  if (punctMatch) cursor += punctMatch[0].length;
  const fillerMatch = FILLER_BRIDGE_REGEX.exec(prompt.slice(cursor));
  if (fillerMatch) {
    cursor += fillerMatch[0].length;
    advanceSpaces();
    const afterFillerPunct = /^[,，:：、]+[ \t]*/.exec(prompt.slice(cursor));
    if (afterFillerPunct) cursor += afterFillerPunct[0].length;
  }
  const newlineMatch = /^\r?\n[ \t]*/.exec(prompt.slice(cursor));
  if (newlineMatch) cursor += newlineMatch[0].length;
  return cursor;
}

export function matchNaturalLanguagePresetPrefix(
  prompt: string,
  presets: ReadonlyArray<AgentPreset>,
): NaturalLanguagePresetMatch | null {
  if (!prompt || presets.length === 0) return null;
  let cursor = /^\s*/.exec(prompt)?.[0].length ?? 0;
  if (cursor >= prompt.length) return null;

  const initialRest = prompt.slice(cursor);
  if (
    LEADING_CODE_OR_QUOTE_REGEX.test(initialRest) ||
    FORBIDDEN_LEADING_PREFIX_REGEX.test(initialRest)
  ) {
    return null;
  }

  for (let step = 0; step < 2; step += 1) {
    const polite = POLITE_PREFIX_STEP_REGEX.exec(prompt.slice(cursor));
    if (!polite) break;
    cursor += polite[0].length;
    if (FORBIDDEN_LEADING_PREFIX_REGEX.test(prompt.slice(cursor))) return null;
  }

  let verbFamily: "use" | "let";
  const afterPolite = prompt.slice(cursor);
  const useMatch = USE_VERB_REGEX.exec(afterPolite);
  if (useMatch) {
    verbFamily = "use";
    cursor += useMatch[0].length;
  } else {
    const letMatch = LET_VERB_REGEX.exec(afterPolite);
    if (!letMatch) return null;
    verbFamily = "let";
    cursor += letMatch[0].length;
  }

  const { byLowerName, sortedByLengthDesc } = groupPresetsByName(presets);
  let matchedGroup: PresetNameGroup | null = null;
  let isQuoted = false;
  let afterNameIdx = cursor;

  const closingQuote = QUOTE_PAIRS[prompt[cursor] ?? ""];
  if (closingQuote) {
    const closeIdx = prompt.indexOf(closingQuote, cursor + 1);
    if (closeIdx <= cursor + 1) return null;
    const rawInner = prompt.slice(cursor + 1, closeIdx);
    if (/[\r\n]/.test(rawInner)) return null;
    const found = byLowerName.get(rawInner.trim().toLowerCase());
    if (!found) return null;
    matchedGroup = found;
    isQuoted = true;
    afterNameIdx = closeIdx + 1;
  } else {
    const maxPresetNameLen = sortedByLengthDesc[0]?.displayName.length ?? 0;
    if (maxPresetNameLen === 0) return null;
    const candidateSlice = prompt.slice(cursor, cursor + maxPresetNameLen).toLowerCase();
    for (const group of sortedByLengthDesc) {
      if (candidateSlice.startsWith(group.lowerName)) {
        matchedGroup = group;
        afterNameIdx = cursor + group.displayName.length;
        break;
      }
    }
    if (!matchedGroup) return null;
  }

  let afterNameWsIdx = afterNameIdx;
  while (
    afterNameWsIdx < prompt.length &&
    (prompt[afterNameWsIdx] === " " || prompt[afterNameWsIdx] === "\t")
  ) {
    afterNameWsIdx += 1;
  }
  const hasKeywordSuffix = KEYWORD_SUFFIX_REGEX.test(prompt.slice(afterNameWsIdx));
  const afterSuffixIdx = hasKeywordSuffix ? afterNameWsIdx + 2 : afterNameIdx;
  const rawAfterSuffix = prompt.slice(afterSuffixIdx);
  const endsWithAsciiWord =
    !isQuoted &&
    !hasKeywordSuffix &&
    ASCII_WORD_CHAR_REGEX.test(matchedGroup.displayName.slice(-1));

  if (verbFamily === "let") {
    if (!hasKeywordSuffix) {
      const trimmedLeft = rawAfterSuffix.replace(/^[ \t]+/, "");
      const hadSpace = trimmedLeft.length < rawAfterSuffix.length;
      if (!matchesDelegationAction(trimmedLeft, isQuoted || hadSpace || !endsWithAsciiWord)) {
        return null;
      }
    }
  } else if (!isQuoted && !hasKeywordSuffix) {
    const validBoundary =
      rawAfterSuffix.length === 0 ||
      /^\s/.test(rawAfterSuffix) ||
      RIGHT_BOUNDARY_PUNCT_REGEX.test(rawAfterSuffix) ||
      matchesDelegationAction(rawAfterSuffix, !endsWithAsciiWord);
    if (!validBoundary) return null;
  }

  if (isPresetInquiryOrComparison(rawAfterSuffix)) return null;

  return {
    presetName: matchedGroup.displayName,
    candidates: matchedGroup.presets,
    stripEnd: computeStripEnd(prompt, afterSuffixIdx),
  };
}
