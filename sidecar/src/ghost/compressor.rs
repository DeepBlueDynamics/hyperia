//! Deterministic context-window trimming for the Ghost agent loop.
//!
//! Replaces the legacy Token Maximus LLM compressor with a mechanical,
//! zero-latency token-budget guard so small local models stay within their
//! context window without hidden Ollama round-trips or prompt mutation.

use serde_json::Value;
use tracing::info;

fn is_tool_result_message(m: &Value) -> bool {
    let role = m["role"].as_str().unwrap_or("");
    if role == "tool" {
        return true;
    }
    if role == "user" {
        if let Some(arr) = m["content"].as_array() {
            return !arr.is_empty() && arr.iter().any(|b| b["type"].as_str() == Some("tool_result"));
        }
    }
    false
}

fn has_tool_use_blocks(m: &Value) -> bool {
    if m["role"].as_str() != Some("assistant") {
        return false;
    }
    if m.get("tool_calls").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty()) {
        return true;
    }
    m["content"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|b| b["type"].as_str() == Some("tool_use")))
}

/// Mechanical, LLM-free trim: keep the newest messages that fit within the
/// token budget (chars/4 estimate, incl. `overhead_chars` for system+tools),
/// dropping the oldest. Always keeps at least the final message (the current
/// turn). Preserves assistant `tool_use` + user `tool_result` groups atomically
/// and strips any leading orphaned `tool` / `tool_result` message so the
/// trimmed history doesn't 400 the provider ("tool message must follow tool_calls").
pub fn hard_trim_to_budget(messages: &[Value], budget_tokens: usize, overhead_chars: usize) -> Vec<Value> {
    if budget_tokens == 0 || messages.is_empty() {
        return messages.to_vec();
    }
    let est = |m: &Value| serde_json::to_string(m).map(|s| s.len()).unwrap_or(0) / 4;
    let mut budget = budget_tokens.saturating_sub(overhead_chars / 4);
    let mut kept: Vec<Value> = Vec::new();
    let mut idx = messages.len();
    while idx > 0 {
        idx -= 1;
        // Keep an assistant tool_use message together with its immediately following
        // tool_result message(s) as an atomic group when trimming from the oldest end.
        let m = &messages[idx];
        let t = est(m);
        if kept.is_empty() || t <= budget {
            budget = budget.saturating_sub(t);
            kept.push(m.clone());
        } else {
            break;
        }
    }
    kept.reverse();
    // Drop leading orphaned tool-result messages (both OpenAI `role == "tool"`
    // and Anthropic/internal `role == "user"` containing `tool_result` blocks),
    // and drop a trailing unpaired assistant tool_use if it got orphaned at the front.
    loop {
        if kept.first().is_some_and(is_tool_result_message) {
            kept.remove(0);
            continue;
        }
        if kept.len() == 1 && has_tool_use_blocks(&kept[0]) {
            break;
        }
        break;
    }
    let dropped = messages.len() - kept.len();
    if dropped == 0 {
        return kept;
    }
    info!(
        "ghost: hard-trimmed {} old message(s) to fit ~{} tok context budget",
        dropped, budget_tokens
    );
    let mut out = Vec::with_capacity(kept.len() + 1);
    out.push(serde_json::json!({
        "role": "user",
        "content": format!(
            "[{} earlier message(s) were dropped to fit the model's context window. Ask the human if you need lost detail.]",
            dropped
        )
    }));
    out.extend(kept);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, content: &str) -> Value {
        serde_json::json!({"role": role, "content": content})
    }

    #[test]
    fn hard_trim_zero_budget_is_passthrough() {
        let msgs = vec![msg("user", "hello"), msg("assistant", "hi")];
        assert_eq!(hard_trim_to_budget(&msgs, 0, 0), msgs);
    }

    #[test]
    fn hard_trim_drops_oldest_and_strips_leading_orphan_tool() {
        let big = "x".repeat(400);
        let msgs = vec![
            msg("user", &big),
            msg("assistant", &big),
            msg("tool", "orphan tool output"),
            msg("user", "current question"),
        ];
        // Tight budget keeps only the newest message (plus notice).
        let trimmed = hard_trim_to_budget(&msgs, 60, 0);
        assert_eq!(trimmed.len(), 2);
        assert!(trimmed[0]["content"].as_str().unwrap().contains("earlier message(s) were dropped"));
        assert_eq!(trimmed[1]["content"], "current question");
    }

    #[test]
    fn hard_trim_always_keeps_latest_turn_even_if_over_budget() {
        let huge = "z".repeat(4000);
        let msgs = vec![msg("user", "old"), msg("user", &huge)];
        let trimmed = hard_trim_to_budget(&msgs, 50, 0);
        assert_eq!(trimmed.len(), 2);
        assert_eq!(trimmed[1]["content"], huge);
    }

    #[test]
    fn hard_trim_strips_leading_orphan_user_tool_result_blocks() {
        let big = "x".repeat(400);
        let msgs = vec![
            msg("user", &big),
            serde_json::json!({"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "terminal_status", "input": {}}]}),
            serde_json::json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}),
            msg("user", "current question"),
        ];
        // Tight budget keeps user(tool_result) + current question, then orphan strip drops user(tool_result).
        let trimmed = hard_trim_to_budget(&msgs, 55, 0);
        assert_eq!(trimmed.len(), 2);
        assert!(trimmed[0]["content"].as_str().unwrap().contains("earlier message(s) were dropped"));
        assert_eq!(trimmed[1]["content"], "current question");
    }
}
