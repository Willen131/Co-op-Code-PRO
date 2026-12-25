//! @layer L2
//! @purpose MCP extension tool group prewarm resolution combining explicit groups and CN/EN prompt intent
//! @invariants Zero panics; excludes code blocks, quotes, negations, and conceptual questions; aligns browser/preview
//! @public-surface PREWARM_GROUP_ORDER, detect_prewarm_tool_groups_from_prompt, has_visual_context_records, merge_prewarm_tool_groups, resolve_prewarm_tool_groups, resolve_prewarm_tool_groups_with_context

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

pub const PREWARM_GROUP_ORDER: &[&str] = &["browser", "preview", "devices"];

struct PrewarmRegexes {
    fenced_code: Regex,
    blockquote_line: Regex,
    inline_code: Regex,
    clause_split: Regex,
    negated_browser: Regex,
    negated_device: Regex,
    conceptual_browser_direct: Regex,
    what_is_browser: Regex,
    what_is_browser_visual_tail: Regex,
    conceptual_device: Regex,
    browser_action: Regex,
    explicit_browser_target: Regex,
    external_url: Regex,
    url_nav_verb: Regex,
    page_visual_intent: Regex,
    device_action: Regex,
    device_target: Regex,
}

fn prewarm_regexes() -> Option<&'static PrewarmRegexes> {
    static RE: OnceLock<Option<PrewarmRegexes>> = OnceLock::new();
    RE.get_or_init(|| {
        Some(PrewarmRegexes {
            fenced_code: Regex::new(r"(?s)(?:```.*?(?:```|$)|~~~.*?(?:~~~|$))").ok()?,
            blockquote_line: Regex::new(r"(?m)^\s*>.*$").ok()?,
            inline_code: Regex::new(r"`[^`\r\n]*`").ok()?,
            clause_split: Regex::new(r"[\r\n。！？!?；;，,]+").ok()?,
            negated_browser: Regex::new(
                r"(?i)(?:不要|不用|别|无需|不需要|勿|切勿|禁止|先别|暂不|不要去|不用去|不需要去)[^\n。！？!?,，；;]{0,12}(?:打开|启动|访问|进入|跳转|导航|使用|调用|启用|展开|看|预览|浏览|截(?:一?张|个)?图|截屏|操作|浏览器)|(?:\b(?:don't|do\s+not|never|avoid|skip|without|no\s+need\s+to|stop)\b[^.!?\n,;]{0,28}\b(?:open|opening|launch|launching|visit|visiting|navigate|navigating|browse|browsing|load|loading|use|using|preview|previewing|browser|screenshot)\b|\bno\s+(?:browser|preview)\b)",
            ).ok()?,
            negated_device: Regex::new(
                r"(?i)(?:不要|不用|别|无需|不需要|勿|切勿|禁止|先别|暂不)[^\n。！？!?,，；;]{0,12}(?:打开|启动|使用|调用|操作|模拟器|仿真器|设备)|(?:\b(?:don't|do\s+not|never|avoid|skip|without|no\s+need\s+to|stop)\b[^.!?\n,;]{0,28}\b(?:open|opening|launch|launching|boot|use|using|simulator|emulator|device)\b|\bno\s+(?:simulator|emulator)\b)",
            ).ok()?,
            conceptual_browser_direct: Regex::new(
                r"(?i)(?:(?:浏览器|网页|页面)(?:兼容性|原理|机制|内核|渲染流程|事件循环|安全策略|区别|差异|怎么写|如何写|为什么会)|(?:怎么写|如何写|为什么|原理|概念|介绍一下|解释一下)[^\n。！？!?,，；;]{0,16}(?:浏览器|兼容性)|\b(?:how\s+does|why\s+does|what\s+is|explain)\b[^.!?\n,;]{0,24}\b(?:browser|compatibility)\b|\bbrowser\s+compatib)",
            ).ok()?,
            what_is_browser: Regex::new(r"(?:浏览器(?:引擎|内核)?|兼容性)是什么").ok()?,
            what_is_browser_visual_tail: Regex::new(
                r"^[^\n。！？!?,，；;]{0,4}(?:样子|内容|标题|版本)",
            ).ok()?,
            conceptual_device: Regex::new(
                r"(?i)(?:(?:模拟器|仿真器)(?:原理|机制|区别|差异|怎么写|是什么|为什么会)|\b(?:how\s+does|why\s+does|what\s+is|explain)\b[^.!?\n,;]{0,24}\b(?:simulator|emulator)\b)",
            ).ok()?,
            browser_action: Regex::new(
                r"(?i)(?:打开|访问|浏览|进入|点击|截(?:一?张|个)?图|截屏|操作|检查|查看|调试|测试|刷新|预览|渲染|看下|看一下|看看|验证|演示|录屏|录制|登录|填表|滚动|跳转|导航|\b(?:open|visit|navigate|browse|screenshot|capture|inspect|click|debug|test|refresh|reload|preview|render|check|verify|record|scroll|interact|load|view)\b)",
            ).ok()?,
            explicit_browser_target: Regex::new(
                r"(?i)(?:内置浏览器|预览浏览器|浏览器|预览页|页面预览|本地预览|网页|前端页面|预览面板|预览窗口|本地页面|https?://(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\])(?::\d+)?|\b(?:localhost|127\.0\.0\.1):\d+\b|\b(?:built-?in\s+browser|in-app\s+browser|preview\s+browser|preview\s+page|local\s+preview|web\s*page|browser)\b)",
            ).ok()?,
            external_url: Regex::new(r#"(?i)https?://[^\s"'<>]+"#).ok()?,
            url_nav_verb: Regex::new(
                r"(?i)(?:打开|访问|浏览|进入|跳转|导航|\b(?:open|visit|navigate|browse|load)\b)",
            ).ok()?,
            page_visual_intent: Regex::new(
                r"(?i)(?:截(?:一?张|个)?图|截屏|页面|网页|排版|标题|布局|样式|视觉|渲染|看看|看下|看一下|检查|点击|交互|\b(?:screenshot|capture|page|layout|title|inspect|click|render)\b)",
            ).ok()?,
            device_action: Regex::new(
                r"(?i)(?:打开|启动|截(?:一?张|个)?图|截屏|操作|检查|查看|调试|测试|运行|连接|列出|关闭|控制|点击|录屏|\b(?:open|launch|boot|screenshot|tap|inspect|debug|test|run|list|close|start|control|connect)\b)",
            ).ok()?,
            device_target: Regex::new(
                r"(?i)(?:iOS\s*模拟器|Android\s*模拟器|安卓模拟器|模拟器|仿真器|设备面板|真机|手机设备|\b(?:ios\s+simulator|android\s+emulator|simulator|emulator|device\s+panel|agent-device|mobile\s+device)\b)",
            ).ok()?,
        })
    })
    .as_ref()
}

fn is_conceptual_browser_clause(re: &PrewarmRegexes, clause: &str) -> bool {
    if re.conceptual_browser_direct.is_match(clause) {
        return true;
    }
    for m in re.what_is_browser.find_iter(clause) {
        let tail = &clause[m.end()..];
        if !re.what_is_browser_visual_tail.is_match(tail) {
            return true;
        }
    }
    false
}

fn strip_non_intent_text(re: &PrewarmRegexes, text: &str) -> String {
    let step1 = re.fenced_code.replace_all(text, " ");
    let step2 = re.blockquote_line.replace_all(&step1, " ");
    re.inline_code.replace_all(&step2, " ").into_owned()
}

pub fn detect_prewarm_tool_groups_from_prompt(prompt: &str) -> Vec<String> {
    if prompt.trim().is_empty() {
        return Vec::new();
    }
    let Some(re) = prewarm_regexes() else {
        return Vec::new();
    };
    let cleaned = strip_non_intent_text(re, prompt);
    let clauses: Vec<&str> = re
        .clause_split
        .split(&cleaned)
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .collect();
    if clauses.is_empty() {
        return Vec::new();
    }

    let mut positive_browser_clauses = Vec::new();
    let mut want_browser = false;
    let mut want_devices = false;

    for clause in clauses {
        if !re.negated_browser.is_match(clause) && !is_conceptual_browser_clause(re, clause) {
            positive_browser_clauses.push(clause);
            if !want_browser
                && re.browser_action.is_match(clause)
                && re.explicit_browser_target.is_match(clause)
            {
                want_browser = true;
            }
        }
        if !want_devices
            && !re.negated_device.is_match(clause)
            && !re.conceptual_device.is_match(clause)
            && re.device_action.is_match(clause)
            && re.device_target.is_match(clause)
        {
            want_devices = true;
        }
    }

    if !want_browser
        && positive_browser_clauses
            .iter()
            .any(|c| re.url_nav_verb.is_match(c))
        && positive_browser_clauses
            .iter()
            .any(|c| re.external_url.is_match(c))
        && positive_browser_clauses
            .iter()
            .any(|c| re.page_visual_intent.is_match(c))
    {
        want_browser = true;
    }

    let mut groups = Vec::new();
    if want_browser {
        groups.push(String::from("browser"));
        groups.push(String::from("preview"));
    }
    if want_devices {
        groups.push(String::from("devices"));
    }
    groups
}

pub fn has_visual_context_records(context: Option<&Value>) -> bool {
    let Some(records) = context
        .and_then(Value::as_object)
        .and_then(|o| o.get("records"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    records.iter().any(|rec| {
        matches!(
            rec.get("kind").and_then(Value::as_str),
            Some("element" | "preview-annotation")
        )
    })
}

pub fn merge_prewarm_tool_groups(lists: &[&[String]]) -> Vec<String> {
    let mut seen: HashSet<&'static str> = HashSet::new();
    for list in lists {
        for item in *list {
            match item.trim().to_ascii_lowercase().as_str() {
                "browser" => {
                    seen.insert("browser");
                }
                "preview" => {
                    seen.insert("preview");
                }
                "devices" => {
                    seen.insert("devices");
                }
                _ => {}
            }
        }
    }
    PREWARM_GROUP_ORDER
        .iter()
        .filter(|g| seen.contains(**g))
        .map(|g| (*g).to_owned())
        .collect()
}

pub fn resolve_prewarm_tool_groups(explicit: &[String], prompt: &str) -> Vec<String> {
    let detected = detect_prewarm_tool_groups_from_prompt(prompt);
    let raw = merge_prewarm_tool_groups(&[explicit, &detected]);
    align_browser_preview(raw)
}

pub fn resolve_prewarm_tool_groups_with_context(
    explicit: &[String],
    preset_preload: &[String],
    context: Option<&Value>,
    prompt: &str,
    read_only: bool,
) -> Vec<String> {
    if read_only {
        return Vec::new();
    }
    let visual: Vec<String> = if has_visual_context_records(context) {
        vec![String::from("browser"), String::from("preview")]
    } else {
        Vec::new()
    };
    let detected = detect_prewarm_tool_groups_from_prompt(prompt);
    let raw = merge_prewarm_tool_groups(&[explicit, &visual, preset_preload, &detected]);
    align_browser_preview(raw)
}

fn align_browser_preview(groups: Vec<String>) -> Vec<String> {
    if groups.iter().any(|g| g == "browser" || g == "preview") {
        let pair = vec![String::from("browser"), String::from("preview")];
        merge_prewarm_tool_groups(&[&groups, &pair])
    } else {
        groups
    }
}
