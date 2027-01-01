import type { AgentPreset } from "@coop-code/contracts";

export interface NaturalLanguagePresetMatch {
  readonly presetName: string;
  readonly candidates: ReadonlyArray<AgentPreset>;
  readonly stripEnd: number;
}

const QUOTE_PAIRS: Readonly<Record<string, string>> = {
  "「": "」",
  "『": "』",
  "“": "”",
  "‘": "’",
  '"': '"',
  "'": "'",
};
const LEADING_CODE_OR_QUOTE_REGEX = /^(?:```|~~~|`|>)/;
const FORBIDDEN_LEADING_PREFIX_REGEX =
  /^(?:不要再|不要|别再|先不要|先别|暂不|暂时不要|暂时不|不用|不需要|不需|不必|请勿|切勿|勿|无需|严禁|禁止|取消|停止|如果|假如|要是|倘若|万一|假设|若是|只要|除非|为什么|为何|为啥|怎么|如何|怎样|是不是|是否|能不能|能否|可不可以|可以吗|好不好|行不行|请问|想问|问一下|问下)/;
const POLITE_PREFIX_STEP_REGEX = /^(?:请(?:帮我|帮忙|你)?|麻烦(?:帮我|帮忙|你)?|帮我|帮忙)[ \t]*/;
const USE_VERB_REGEX = /^(?:使用|调用|启用|运行|用)[ \t]*/;
const LET_VERB_REGEX = /^让[ \t]*/;
const ENGLISH_VERB_REGEX = /^(?:please[ \t]+)?(?:use|run|invoke|call|let)[ \t]+(?:the[ \t]+)?/i;
const KEYWORD_SUFFIX_REGEX =
  /^(?:[ \t]*(?:预设|模板|智能体)|[ \t]+(?:preset|agent)(?=$|[\s,:，：]))/i;
const RIGHT_BOUNDARY_PUNCT_REGEX = /^[,，.。:：;；!！?？、\n\r]/;
const DELEGATION_ACTION_CONNECTOR_REGEX =
  /^(?:帮我|帮忙|替我|给我|为我|执行|检查|审查|分析|排查|运行|处理|验证|扫描|总结|生成|修复|看一下|看看|看下|核对|评估|审计|重构|编写|梳理|诊断|测试|复查|巡检|体检|来|去|跑|写|做|查|找)/;
const ASCII_ACTION_CONNECTOR_REGEX =
  /^(?:review|check|audit|analy[sz]e|inspect|scan|run|fix|verify|summari[sz]e|test|validate|build|write|create|implement|explain|debug|refactor|update|assess|investigate|find|evaluate|design|diagnose|generate|trace|read|compare|resolve|repair|document|extract|plan)(?=$|[\s,:，：])/i;
const FILLER_BRIDGE_REGEX =
  /^(?:来|去)(?=$|[\s,，:：、]|帮我|帮忙|替我|给我|为我|执行|检查|审查|分析|排查|运行|跑|处理|验证|扫描|总结|生成|修复|看|核对|评估|审计|重构|编写|写|做|查|找|梳理|诊断|测试|复查|巡检|体检)/;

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
  return (
    CLAUSE_INQUIRY_OR_COMPARISON_REGEX.test(firstClause) ||
    /[?？]|\b(?:vs|versus|or|better|differences?)\b/i.test(firstClause) ||
    /^(?:don['’]t|do\s+not|never|avoid|if|when|why|how|what|should|can|could|would|is|does)\b/i.test(
      firstClause,
    )
  );
}

export function presetCandidates(
  presets: ReadonlyArray<AgentPreset>,
  reference: string,
): ReadonlyArray<AgentPreset> {
  const exact = reference.trim();
  if (!exact) return [];
  const lower = exact.toLowerCase();
  const id = presets.find((preset) => preset.id === exact);
  if (id) return [id];
  const ids = presets.filter((preset) => preset.id.toLowerCase() === lower);
  if (ids.length) return ids;
  const names = presets.filter((preset) => preset.name.trim().toLowerCase() === lower);
  const exactNames = names.filter((preset) => preset.name.trim() === exact);
  return exactNames.length ? exactNames : names;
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

  const afterPolite = prompt.slice(cursor);
  const english = ENGLISH_VERB_REGEX.exec(afterPolite);
  const letMatch = LET_VERB_REGEX.exec(afterPolite);
  const verb = english ?? letMatch ?? USE_VERB_REGEX.exec(afterPolite);
  if (!verb) return null;
  cursor += verb[0].length;

  const closingQuote = QUOTE_PAIRS[prompt[cursor] ?? ""];
  let reference = "";
  if (closingQuote) {
    const end = prompt.indexOf(closingQuote, cursor + 1);
    if (end <= cursor + 1) return null;
    reference = prompt.slice(cursor + 1, end);
    if (/[\r\n]/.test(reference)) return null;
    cursor = end + 1;
  } else {
    // Prefer the longest reference before checking the following phrase.
    for (const preset of presets) {
      for (const label of [preset.id, preset.name.trim()]) {
        if (label.length <= reference.length) continue;
        const prefix = prompt.slice(cursor, cursor + label.length);
        if (prefix.toLowerCase() === label.toLowerCase()) reference = prefix;
      }
    }
    cursor += reference.length;
  }
  const candidates = presetCandidates(presets, reference);
  const first = candidates[0];
  if (!first) return null;

  const suffix = KEYWORD_SUFFIX_REGEX.exec(prompt.slice(cursor));
  if (suffix) cursor += suffix[0].length;
  const tail = prompt.slice(cursor);
  if (/^[./\\]|^[ \t]*--/.test(tail) || isPresetInquiryOrComparison(tail)) return null;
  const stripEnd = computeStripEnd(prompt, cursor);
  const task = prompt.slice(stripEnd);
  if (task.startsWith("--")) return null;
  const bridge = /^to[ \t]+/i.exec(task);
  const action = bridge ? task.slice(bridge[0].length) : task;
  const clearAction =
    ASCII_ACTION_CONNECTOR_REGEX.test(action) || DELEGATION_ACTION_CONNECTOR_REGEX.test(action);

  if (english || /^\p{ASCII}+$/u.test(reference)) {
    // A bare command such as "run cargo test" also begins with a known name.
    const separated = /^[ \t]*[,，:：]/.test(tail);
    const chineseAction = !english && DELEGATION_ACTION_CONNECTOR_REGEX.test(task);
    if (!closingQuote && !suffix && !chineseAction) {
      if (!clearAction || !(separated || (bridge && /^\s/.test(tail)))) return null;
    }
  } else if (letMatch && !suffix) {
    if (!clearAction) return null;
  } else if (!closingQuote && !suffix && tail && !/^\s/.test(tail)) {
    if (!RIGHT_BOUNDARY_PUNCT_REGEX.test(tail) && !DELEGATION_ACTION_CONNECTOR_REGEX.test(tail)) {
      return null;
    }
  }

  return {
    presetName: first.name,
    candidates,
    stripEnd: bridge && clearAction ? stripEnd + bridge[0].length : stripEnd,
  };
}
