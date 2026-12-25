//! @layer L2
//! @purpose PresetBudgetGuard with 3-identical-call loop detection, 250ms round clustering and soft/hard budget enforcement
//! @invariants 2,048-run LRU; 250ms round gap; 80% tool / 85% token soft steer; hard expiry interrupt
//! @public-surface ROUND_GAP_MS, LOOP_DETECTION_THRESHOLD, MAX_TRACKED_RUNS, THREAD_TAG_RELAY_NEEDED, THREAD_TAG_TOOL_BUDGET_WRAP, PRESET_SOFT_WRAP_UP_STEER_MESSAGE, PRESET_TOOL_STEP_WRAP_UP_STEER_MESSAGE, ToolCallKind, ToolItemStatus, SubstantiveToolItem, BudgetConfig, BudgetEvaluationInput, SteerKind, BudgetGuardDecision, PresetBudgetGuard, build_substantive_tool_signature, detect_repeated_tool_call_loop, count_tool_rounds

use std::collections::{HashMap, HashSet, VecDeque};

use coop_primitives::RunId;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const ROUND_GAP_MS: i64 = 250;
pub const LOOP_DETECTION_THRESHOLD: usize = 3;
pub const MAX_TRACKED_RUNS: usize = 2_048;

pub const THREAD_TAG_RELAY_NEEDED: &str = "coop:relay-needed";
pub const THREAD_TAG_TOOL_BUDGET_WRAP: &str = "coop:tool-budget-wrap";

pub const PRESET_SOFT_WRAP_UP_STEER_MESSAGE: &str = "[BUDGET WRAP-UP] Context budget or round limit nearly exhausted. Stop starting new work. Summarize completed results and list only unfinished work under Remaining. If finished, write \"Remaining: None\" and end this turn immediately.";
pub const PRESET_TOOL_STEP_WRAP_UP_STEER_MESSAGE: &str = "[BUDGET WRAP-UP] Tool step budget nearly exhausted. Stop starting new work. Summarize completed results and list only unfinished work under Remaining. If finished, write \"Remaining: None\" and end this turn immediately.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallKind {
    CommandExecution,
    DynamicTool,
    FileChange,
    FileSearch,
    WebSearch,
    Subagent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolItemStatus {
    Pending,
    Running,
    Waiting,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubstantiveToolItem {
    pub id: String,
    pub node_id: Option<String>,
    pub kind: ToolCallKind,
    pub status: ToolItemStatus,
    pub ordinal: i64,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub tool_name: Option<String>,
    pub text_input: Option<String>,
    pub json_input: Option<Value>,
    pub is_background_monitor: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetConfig {
    pub max_tool_calls: usize,
    pub max_context_tokens: Option<u64>,
    pub max_turns_fallback: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct BudgetEvaluationInput {
    pub run_id: RunId,
    pub run_is_waiting: bool,
    pub budget: BudgetConfig,
    pub items: Vec<SubstantiveToolItem>,
    pub boundary_ordinals: Vec<i64>,
    pub used_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerKind {
    Tool,
    Context,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BudgetGuardDecision {
    None,
    Steer {
        kind: SteerKind,
        message_id: String,
        steer_message: String,
        add_tags: Vec<String>,
    },
    Interrupt {
        reason: String,
        add_tags: Vec<String>,
    },
}

fn normalize_summary_text(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(240).collect()
}

fn canonicalize_tool_input(value: &Value, depth: usize) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => normalize_summary_text(s),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(arr) => {
            if depth >= 4 {
                return String::from("[nested]");
            }
            let inner: Vec<String> = arr
                .iter()
                .map(|v| canonicalize_tool_input(v, depth + 1))
                .collect();
            format!("[{}]", inner.join(","))
        }
        Value::Object(map) => {
            if depth >= 4 {
                return String::from("[nested]");
            }
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(l, _)| *l);
            let inner: Vec<String> = entries
                .into_iter()
                .map(|(k, v)| format!("{k}:{}", canonicalize_tool_input(v, depth + 1)))
                .collect();
            format!("{{{}}}", inner.join(","))
        }
    }
}

pub fn build_substantive_tool_signature(item: &SubstantiveToolItem) -> Option<String> {
    match item.kind {
        ToolCallKind::CommandExecution => {
            let summary = normalize_summary_text(item.text_input.as_deref().unwrap_or(""));
            (!summary.is_empty()).then(|| format!("command_execution||{summary}"))
        }
        ToolCallKind::DynamicTool => {
            let tool = item
                .tool_name
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let summary = item
                .json_input
                .as_ref()
                .map(|v| canonicalize_tool_input(v, 0))
                .or_else(|| item.text_input.as_deref().map(normalize_summary_text))
                .unwrap_or_default();
            (!tool.is_empty() || !summary.is_empty())
                .then(|| format!("dynamic_tool|{tool}|{summary}"))
        }
        ToolCallKind::FileChange => {
            let summary = normalize_summary_text(item.text_input.as_deref().unwrap_or(""));
            (!summary.is_empty()).then(|| format!("file_change||{summary}"))
        }
        ToolCallKind::FileSearch => {
            let summary = normalize_summary_text(item.text_input.as_deref().unwrap_or(""));
            (!summary.is_empty()).then(|| format!("file_search||{summary}"))
        }
        ToolCallKind::WebSearch => {
            let summary = normalize_summary_text(item.text_input.as_deref().unwrap_or(""));
            (!summary.is_empty()).then(|| format!("web_search||{summary}"))
        }
        ToolCallKind::Subagent => {
            let tool = item
                .tool_name
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let summary = normalize_summary_text(item.text_input.as_deref().unwrap_or(""));
            (!summary.is_empty()).then(|| format!("subagent|{tool}|{summary}"))
        }
    }
}

pub fn detect_repeated_tool_call_loop(items: &[SubstantiveToolItem], threshold: usize) -> bool {
    if threshold < 2 {
        return false;
    }
    let mut ordered: Vec<(usize, &SubstantiveToolItem)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| matches!(item.status, ToolItemStatus::Completed | ToolItemStatus::Failed))
        .collect();
    ordered.sort_by(|(li, l), (ri, r)| l.ordinal.cmp(&r.ordinal).then_with(|| li.cmp(ri)));
    if ordered.len() < threshold {
        return false;
    }
    let tail = &ordered[ordered.len() - threshold..];
    let Some(first_sig) = build_substantive_tool_signature(tail[0].1) else {
        return false;
    };
    tail.iter()
        .all(|(_, item)| build_substantive_tool_signature(item).as_deref() == Some(first_sig.as_str()))
}

struct CollectedCall {
    ordinal: i64,
    started_at: Option<i64>,
    completed_at: Option<i64>,
}

fn collect_calls(items: &[SubstantiveToolItem]) -> (HashMap<String, CollectedCall>, Option<i64>) {
    let mut calls: HashMap<String, CollectedCall> = HashMap::new();
    let mut open: HashMap<String, i64> = HashMap::new();
    let mut background: HashSet<String> = HashSet::new();

    for item in items {
        let key = item.node_id.clone().unwrap_or_else(|| item.id.clone());
        if item.kind == ToolCallKind::Subagent
            || (item.kind == ToolCallKind::CommandExecution && item.is_background_monitor)
        {
            background.insert(key.clone());
        }
        match item.status {
            ToolItemStatus::Completed | ToolItemStatus::Failed => {
                calls.insert(
                    key,
                    CollectedCall {
                        ordinal: item.ordinal,
                        started_at: item.started_at_ms,
                        completed_at: item.completed_at_ms,
                    },
                );
            }
            ToolItemStatus::Pending | ToolItemStatus::Running | ToolItemStatus::Waiting => {
                if item.completed_at_ms.is_none()
                    && let Some(start) = item.started_at_ms
                {
                    open.insert(key, start);
                }
            }
        }
    }

    let mut open_start: Option<i64> = None;
    for (id, start) in open {
        if !calls.contains_key(&id) && !background.contains(&id) {
            open_start = Some(open_start.map_or(start, |cur| cur.min(start)));
        }
    }
    for id in background {
        if let Some(call) = calls.get_mut(&id) {
            call.completed_at = call.started_at;
        }
    }
    (calls, open_start)
}

pub fn count_tool_rounds(items: &[SubstantiveToolItem], boundary_ordinals: &[i64]) -> usize {
    let (calls, open_start) = collect_calls(items);
    count_collected_rounds(&calls, open_start, boundary_ordinals)
}

fn count_collected_rounds(
    calls: &HashMap<String, CollectedCall>,
    open_start: Option<i64>,
    boundary_ordinals: &[i64],
) -> usize {
    let mut ordered: Vec<&CollectedCall> = calls.values().collect();
    ordered.sort_by(|a, b| {
        let a_start = a.started_at.unwrap_or(i64::MAX);
        let b_start = b.started_at.unwrap_or(i64::MAX);
        a_start.cmp(&b_start).then_with(|| a.ordinal.cmp(&b.ordinal))
    });
    let mut rounds = 0usize;
    let mut round_end: Option<i64> = None;
    let mut round_open_infinite = false;
    let mut previous_ordinal = -1i64;
    let mut previous_start: Option<i64> = None;

    for call in ordered {
        let Some(start) = call.started_at else {
            rounds += 1;
            continue;
        };
        let past_round_end = !round_open_infinite && round_end.is_none_or(|end| start >= end);
        if past_round_end {
            let gap_exceeded = round_end
                .is_none_or(|end| start.saturating_sub(end) > ROUND_GAP_MS)
                && previous_start
                    .is_none_or(|prev| start.saturating_sub(prev) > ROUND_GAP_MS);
            let crossed_boundary = boundary_ordinals
                .iter()
                .any(|&ord| ord > previous_ordinal && ord < call.ordinal);
            if gap_exceeded || crossed_boundary {
                rounds += 1;
            }
        }
        let end_candidate = call.completed_at.unwrap_or(start).max(start);
        round_end = Some(round_end.map_or(end_candidate, |cur| cur.max(end_candidate)));
        if let Some(open) = open_start
            && (start >= open || round_end.is_some_and(|e| e > open))
        {
            round_open_infinite = true;
        }
        previous_ordinal = call.ordinal;
        previous_start = Some(start);
    }
    rounds
}

#[derive(Debug, Clone, Copy)]
enum SteerReceipt {
    Pending,
    Confirmed { rounds: usize, tool_count: usize },
}

#[derive(Debug, Clone)]
struct SteerRecord {
    rounds: usize,
    tool_count: usize,
    message_id: String,
    receipt: Option<SteerReceipt>,
}

#[derive(Debug, Default)]
struct RunBudgetState {
    tool_steer: Option<SteerRecord>,
    context_steer: Option<SteerRecord>,
    interrupted: bool,
}

struct GuardInner {
    order: VecDeque<RunId>,
    runs: HashMap<RunId, RunBudgetState>,
}

pub struct PresetBudgetGuard {
    max_tracked_runs: usize,
    inner: Mutex<GuardInner>,
}

impl Default for PresetBudgetGuard {
    fn default() -> Self {
        Self::new(MAX_TRACKED_RUNS)
    }
}

fn is_steer_expired(
    steer: Option<&SteerRecord>,
    limit: Option<usize>,
    max_tool_calls: usize,
    completed_tool_count: usize,
    rounds: usize,
) -> bool {
    let Some(steer) = steer else {
        return limit == Some(1);
    };
    let grace = ((0.2 * max_tool_calls as f64).ceil() as usize).max(12);
    let ceiling = max_tool_calls.max(steer.tool_count).saturating_add(grace);
    if completed_tool_count >= ceiling {
        return true;
    }
    if rounds.saturating_sub(steer.rounds) >= 2 {
        return true;
    }
    if let Some(SteerReceipt::Confirmed {
        rounds: rec_rounds,
        tool_count: rec_tools,
    }) = steer.receipt
        && rounds > steer.rounds.max(rec_rounds)
        && completed_tool_count > steer.tool_count.max(rec_tools)
    {
        return true;
    }
    false
}

impl PresetBudgetGuard {
    pub fn new(max_tracked_runs: usize) -> Self {
        Self {
            max_tracked_runs: max_tracked_runs.max(1),
            inner: Mutex::new(GuardInner {
                order: VecDeque::new(),
                runs: HashMap::new(),
            }),
        }
    }

    fn touch_run<'a>(
        inner: &'a mut GuardInner,
        max_runs: usize,
        run_id: &RunId,
    ) -> &'a mut RunBudgetState {
        if let Some(pos) = inner.order.iter().position(|id| id == run_id) {
            inner.order.remove(pos);
        }
        inner.order.push_back(run_id.clone());
        while inner.order.len() > max_runs {
            if let Some(oldest) = inner.order.pop_front() {
                inner.runs.remove(&oldest);
            }
        }
        inner.runs.entry(run_id.clone()).or_default()
    }

    pub fn mark_steer_pending(&self, run_id: &RunId, message_id: &str) {
        let mut inner = self.inner.lock();
        if let Some(state) = inner.runs.get_mut(run_id) {
            for slot in [&mut state.tool_steer, &mut state.context_steer] {
                if let Some(rec) = slot.as_mut()
                    && rec.message_id == message_id
                    && rec.receipt.is_none()
                {
                    rec.receipt = Some(SteerReceipt::Pending);
                }
            }
        }
    }

    pub fn confirm_steer_receipt(
        &self,
        run_id: &RunId,
        message_id: &str,
        rounds: usize,
        tool_count: usize,
    ) {
        let mut inner = self.inner.lock();
        if let Some(state) = inner.runs.get_mut(run_id) {
            for slot in [&mut state.tool_steer, &mut state.context_steer] {
                if let Some(rec) = slot.as_mut()
                    && rec.message_id == message_id
                {
                    rec.receipt = Some(SteerReceipt::Confirmed { rounds, tool_count });
                }
            }
        }
    }

    pub fn clear_run(&self, run_id: &RunId) {
        let mut inner = self.inner.lock();
        if let Some(pos) = inner.order.iter().position(|id| id == run_id) {
            inner.order.remove(pos);
        }
        inner.runs.remove(run_id);
    }

    pub fn evaluate_run(&self, input: &BudgetEvaluationInput) -> BudgetGuardDecision {
        let (calls, open_start) = collect_calls(&input.items);
        let completed_tool_count = calls.len();
        if completed_tool_count == 0 {
            return BudgetGuardDecision::None;
        }
        let mut inner = self.inner.lock();
        let state = Self::touch_run(&mut inner, self.max_tracked_runs, &input.run_id);
        if state.interrupted {
            return BudgetGuardDecision::None;
        }
        if detect_repeated_tool_call_loop(&input.items, LOOP_DETECTION_THRESHOLD) {
            state.interrupted = true;
            return BudgetGuardDecision::Interrupt {
                reason: String::from("Repeated identical tool call loop detected."),
                add_tags: vec![String::from(THREAD_TAG_RELAY_NEEDED)],
            };
        }
        let max_tools = input.budget.max_tool_calls.max(1);
        let token_budget = input.budget.max_context_tokens.zip(input.used_tokens);
        let turns = if token_budget.is_some() {
            None
        } else {
            input.budget.max_turns_fallback
        };
        let tool_soft_threshold = ((0.8 * max_tools as f64).ceil() as usize)
            .min(max_tools.saturating_sub(1))
            .max(1);
        let tool_soft = completed_tool_count >= tool_soft_threshold;
        let token_soft =
            token_budget.is_some_and(|(max_tok, used)| (used as f64) >= 0.85 * (max_tok as f64));
        let tool_hard = completed_tool_count >= max_tools;
        let token_hard = token_budget.is_some_and(|(max_tok, used)| used >= max_tok);
        let rounds = count_collected_rounds(&calls, open_start, &input.boundary_ordinals);
        let context_hard = token_hard || turns.is_some_and(|t| rounds >= t);
        let context_soft = token_soft || turns.is_some_and(|t| rounds >= t.saturating_sub(2).max(1));

        if tool_hard
            && is_steer_expired(state.tool_steer.as_ref(), Some(max_tools), max_tools, completed_tool_count, rounds)
        {
            state.interrupted = true;
            return BudgetGuardDecision::Interrupt {
                reason: String::from("Tool step budget hard limit reached."),
                add_tags: vec![String::from(THREAD_TAG_RELAY_NEEDED)],
            };
        }
        if context_hard
            && is_steer_expired(state.context_steer.as_ref(), turns, max_tools, completed_tool_count, rounds)
        {
            state.interrupted = true;
            return BudgetGuardDecision::Interrupt {
                reason: String::from("Context budget hard limit reached."),
                add_tags: vec![String::from(THREAD_TAG_RELAY_NEEDED)],
            };
        }
        if input.run_is_waiting {
            return BudgetGuardDecision::None;
        }
        let first_steer = state.tool_steer.is_none() && state.context_steer.is_none();
        if tool_soft && state.tool_steer.is_none() {
            let message_id = format!("message:preset-budget-steer:tool:{}", input.run_id);
            state.tool_steer = Some(SteerRecord {
                rounds,
                tool_count: completed_tool_count,
                message_id: message_id.clone(),
                receipt: None,
            });
            let mut tags = vec![String::from(THREAD_TAG_TOOL_BUDGET_WRAP)];
            if first_steer {
                tags.insert(0, String::from(THREAD_TAG_RELAY_NEEDED));
            }
            return BudgetGuardDecision::Steer {
                kind: SteerKind::Tool,
                message_id,
                steer_message: String::from(PRESET_TOOL_STEP_WRAP_UP_STEER_MESSAGE),
                add_tags: tags,
            };
        }
        if context_soft && state.context_steer.is_none() {
            let message_id = format!("message:preset-budget-steer:{}", input.run_id);
            state.context_steer = Some(SteerRecord {
                rounds,
                tool_count: completed_tool_count,
                message_id: message_id.clone(),
                receipt: None,
            });
            let tags = if first_steer {
                vec![String::from(THREAD_TAG_RELAY_NEEDED)]
            } else {
                Vec::new()
            };
            return BudgetGuardDecision::Steer {
                kind: SteerKind::Context,
                message_id,
                steer_message: String::from(PRESET_SOFT_WRAP_UP_STEER_MESSAGE),
                add_tags: tags,
            };
        }
        BudgetGuardDecision::None
    }
}
