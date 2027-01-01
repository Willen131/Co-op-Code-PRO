export type PrewarmToolGroup = "browser" | "preview" | "devices";

export const COOP_TOOL_HELP_NAME = "coop_tool_help";
export const COOP_TOOL_CALL_NAME = "coop_tool_call";

const PREWARM_GROUP_ORDER: ReadonlyArray<PrewarmToolGroup> = ["browser", "preview", "devices"];

const FENCED_CODE_RE = /(?:```[\s\S]*?(?:```|$)|~~~[\s\S]*?(?:~~~|$))/g;
const BLOCKQUOTE_LINE_RE = /^\s*>.*$/gm;
const INLINE_CODE_RE = /`[^`\r\n]*`/g;
const CLAUSE_SPLIT_RE = /[\r\n。！？!?；;，,]+/u;

const NEGATED_BROWSER_RE =
  /(?:不要|不用|别|无需|不需要|勿|切勿|禁止|先别|暂不|不要去|不用去|不需要去)[^\n。！？!?,，；;]{0,12}(?:打开|启动|访问|进入|跳转|导航|使用|调用|启用|展开|看|预览|浏览|截(?:一?张|个)?图|截屏|操作|浏览器)|(?:\b(?:don't|do\s+not|never|avoid|skip|without|no\s+need\s+to|stop)\b[^.!?\n,;]{0,28}\b(?:open|opening|launch|launching|visit|visiting|navigate|navigating|browse|browsing|load|loading|use|using|preview|previewing|browser|screenshot)\b|\bno\s+(?:browser|preview)\b)/iu;

const NEGATED_DEVICE_RE =
  /(?:不要|不用|别|无需|不需要|勿|切勿|禁止|先别|暂不)[^\n。！？!?,，；;]{0,12}(?:打开|启动|使用|调用|操作|模拟器|仿真器|设备)|(?:\b(?:don't|do\s+not|never|avoid|skip|without|no\s+need\s+to|stop)\b[^.!?\n,;]{0,28}\b(?:open|opening|launch|launching|boot|use|using|simulator|emulator|device)\b|\bno\s+(?:simulator|emulator)\b)/iu;

const CONCEPTUAL_BROWSER_RE =
  /(?:(?:浏览器|网页|页面)(?:兼容性|原理|机制|内核|渲染流程|事件循环|安全策略|区别|差异|怎么写|如何写|为什么会)|(?:浏览器(?:引擎|内核)?|兼容性)是什么(?![^\n。！？!?,，；;]{0,4}(?:样子|内容|标题|版本))|(?:怎么写|如何写|为什么|原理|概念|介绍一下|解释一下)[^\n。！？!?,，；;]{0,16}(?:浏览器|兼容性)|\b(?:how\s+does|why\s+does|what\s+is|explain)\b[^.!?\n,;]{0,24}\b(?:browser|compatibility)\b|\bbrowser\s+compatib)/iu;

const CONCEPTUAL_DEVICE_RE =
  /(?:(?:模拟器|仿真器)(?:原理|机制|区别|差异|怎么写|是什么|为什么会)|\b(?:how\s+does|why\s+does|what\s+is|explain)\b[^.!?\n,;]{0,24}\b(?:simulator|emulator)\b)/iu;

const BROWSER_ACTION_RE =
  /(?:打开|访问|浏览|进入|点击|截(?:一?张|个)?图|截屏|操作|检查|查看|调试|测试|刷新|预览|渲染|看下|看一下|看看|验证|演示|录屏|录制|登录|填表|滚动|跳转|导航|\b(?:open|visit|navigate|browse|screenshot|capture|inspect|click|debug|test|refresh|reload|preview|render|check|verify|record|scroll|interact|load|view)\b)/iu;

const EXPLICIT_BROWSER_TARGET_RE =
  /(?:内置浏览器|预览浏览器|浏览器|预览页|页面预览|本地预览|网页|前端页面|预览面板|预览窗口|本地页面|https?:\/\/(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\])(?::\d+)?|\b(?:localhost|127\.0\.0\.1):\d+\b|\b(?:built-?in\s+browser|in-app\s+browser|preview\s+browser|preview\s+page|local\s+preview|web\s*page|browser)\b)/iu;

const EXTERNAL_URL_RE = /https?:\/\/[^\s"'<>]+/iu;

const URL_NAVIGATION_VERB_RE =
  /(?:打开|访问|浏览|进入|跳转|导航|\b(?:open|visit|navigate|browse|load)\b)/iu;

const PAGE_VISUAL_INTENT_RE =
  /(?:截(?:一?张|个)?图|截屏|页面|网页|排版|标题|布局|样式|视觉|渲染|看看|看下|看一下|检查|点击|交互|\b(?:screenshot|capture|page|layout|title|inspect|click|render)\b)/iu;

const DEVICE_ACTION_RE =
  /(?:打开|启动|截(?:一?张|个)?图|截屏|操作|检查|查看|调试|测试|运行|连接|列出|关闭|控制|点击|录屏|\b(?:open|launch|boot|screenshot|tap|inspect|debug|test|run|list|close|start|control|connect)\b)/iu;

const DEVICE_TARGET_RE =
  /(?:iOS\s*模拟器|Android\s*模拟器|安卓模拟器|模拟器|仿真器|设备面板|真机|手机设备|\b(?:ios\s+simulator|android\s+emulator|simulator|emulator|device\s+panel|agent-device|mobile\s+device)\b)/iu;

function stripNonIntentText(text: string): string {
  return text
    .replace(FENCED_CODE_RE, " ")
    .replace(BLOCKQUOTE_LINE_RE, " ")
    .replace(INLINE_CODE_RE, " ");
}

export function detectPrewarmToolGroupsFromPrompt(text: string): ReadonlyArray<PrewarmToolGroup> {
  if (!text || text.trim().length === 0) return [];
  const cleaned = stripNonIntentText(text);
  const clauses = cleaned
    .split(CLAUSE_SPLIT_RE)
    .map((clause) => clause.trim())
    .filter((clause) => clause.length > 0);
  if (clauses.length === 0) return [];

  const positiveBrowserClauses: Array<string> = [];
  let wantBrowser = false;
  let wantDevices = false;

  for (const clause of clauses) {
    if (!NEGATED_BROWSER_RE.test(clause) && !CONCEPTUAL_BROWSER_RE.test(clause)) {
      positiveBrowserClauses.push(clause);
      if (
        !wantBrowser &&
        BROWSER_ACTION_RE.test(clause) &&
        EXPLICIT_BROWSER_TARGET_RE.test(clause)
      ) {
        wantBrowser = true;
      }
    }
    if (
      !wantDevices &&
      !NEGATED_DEVICE_RE.test(clause) &&
      !CONCEPTUAL_DEVICE_RE.test(clause) &&
      DEVICE_ACTION_RE.test(clause) &&
      DEVICE_TARGET_RE.test(clause)
    ) {
      wantDevices = true;
    }
  }

  if (
    !wantBrowser &&
    positiveBrowserClauses.some((clause) => URL_NAVIGATION_VERB_RE.test(clause)) &&
    positiveBrowserClauses.some((clause) => EXTERNAL_URL_RE.test(clause)) &&
    positiveBrowserClauses.some((clause) => PAGE_VISUAL_INTENT_RE.test(clause))
  ) {
    wantBrowser = true;
  }

  const groups: Array<PrewarmToolGroup> = [];
  if (wantBrowser) {
    groups.push("browser", "preview");
  }
  if (wantDevices) {
    groups.push("devices");
  }
  return groups;
}

export function hasVisualContextRecords(
  records: ReadonlyArray<{ readonly kind: string }> | undefined,
): boolean {
  if (!records || records.length === 0) return false;
  return records.some(
    (record) => record.kind === "element" || record.kind === "preview-annotation",
  );
}

export function mergePrewarmToolGroups(
  ...lists: ReadonlyArray<ReadonlyArray<PrewarmToolGroup> | undefined>
): ReadonlyArray<PrewarmToolGroup> {
  const seen = new Set<PrewarmToolGroup>();
  for (const list of lists) {
    if (!list) continue;
    for (const item of list) {
      if (item === "browser" || item === "preview" || item === "devices") {
        seen.add(item);
      }
    }
  }
  return PREWARM_GROUP_ORDER.filter((group) => seen.has(group));
}

const COOP_PREFIX_RE =
  /^(?:(?:mcp__)?(?:coop[-_]code[-_]direct|coop[-_]code|coopcode)(?:__|[-_.:/ ])|mcp_coop[-_]code_)/i;

export function stripCoopToolPrefix(rawName: string): string {
  const trimmed = rawName.trim().replace(/^Co-op Code\s+/i, "");
  const stripped = trimmed.replace(COOP_PREFIX_RE, "");
  return stripped.length > 0 ? stripped : trimmed;
}

export interface UnwrappedCoopGatewayCall {
  readonly tool: string;
  readonly args: Record<string, unknown> | undefined;
  readonly isHelp: boolean;
}

function asPlainRecord(value: unknown): Record<string, unknown> | undefined {
  if (typeof value === "object" && value !== null && !Array.isArray(value)) {
    return value as Record<string, unknown>;
  }
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
      try {
        const parsed: unknown = JSON.parse(trimmed);
        if (typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)) {
          return parsed as Record<string, unknown>;
        }
      } catch {
        return undefined;
      }
    }
  }
  return undefined;
}

export function unwrapCoopGatewayToolCall(
  toolName: string | null | undefined,
  input: unknown,
): UnwrappedCoopGatewayCall | null {
  if (!toolName) return null;
  const normalized = stripCoopToolPrefix(
    toolName.replace(/\s+(?:complete|completed)\s*$/i, "").trim(),
  );
  if (normalized === COOP_TOOL_HELP_NAME) {
    return { tool: COOP_TOOL_HELP_NAME, args: asPlainRecord(input), isHelp: true };
  }
  if (normalized !== COOP_TOOL_CALL_NAME) return null;
  const record = asPlainRecord(input);
  const targetRaw = record?.tool;
  if (typeof targetRaw !== "string" || targetRaw.trim().length === 0) {
    return { tool: COOP_TOOL_CALL_NAME, args: undefined, isHelp: false };
  }
  const targetTool = stripCoopToolPrefix(targetRaw);
  const targetArgs = asPlainRecord(record?.args);
  return { tool: targetTool, args: targetArgs, isHelp: false };
}

const BROWSER_AUTO_REVEAL_TOOLS: ReadonlySet<string> = new Set([
  "preview_open",
  "preview_navigate",
  "preview_act",
  "preview_click",
  "preview_type",
  "preview_hover",
  "preview_select",
  "preview_drag",
  "preview_scroll",
  "preview_press",
  "preview_upload",
  "preview_snapshot",
  "preview_evaluate",
  "preview_wait_for",
  "preview_resize",
  "preview_set_appearance",
  "preview_dialog",
  "preview_recording_start",
  "browser_navigate",
  "browser_open",
  "html_preview",
]);

export function isBrowserAutoRevealTool(
  toolName: string | null | undefined,
  input?: unknown,
): boolean {
  if (!toolName) return false;
  const unwrapped = unwrapCoopGatewayToolCall(toolName, input);
  if (unwrapped?.isHelp) return false;
  const effectiveName = unwrapped ? unwrapped.tool : stripCoopToolPrefix(toolName);
  return BROWSER_AUTO_REVEAL_TOOLS.has(effectiveName);
}
