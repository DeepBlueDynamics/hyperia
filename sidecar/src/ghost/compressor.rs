//! Deterministic context-window trimming for the Ghost agent loop.
//!
//! Replaces the legacy Token Maximus LLM compressor with a mechanical,
//! zero-latency token-budget guard so small local models stay within their
//! context window without hidden Ollama round-trips or prompt mutation.

use serde_json::Value;
use tracing::info;

/// Mechanical, LLM-free trim: keep the newest messages that fit within the
/// token budget (chars/4 estimate, incl. `overhead_chars` for system+tools),
/// dropping the oldest. Always keeps at least the final message (the current
/// turn). Strips any leading orphaned `tool` result so the trimmed history
/// doesn't 400 the provider ("tool message must follow tool_calls"), and
/// prepends a short note when history was dropped.
pub fn hard_trim_to_budget(messages: &[Value], budget_tokens: usize, overhead_chars: usize) -> Vec<Value> {
    if budget_tokens == 0 || messages.is_empty() {
        return messages.to_vec();
    }
    let est = |m: &Value| serde_json::to_string(m).map(|s| s.len()).unwrap_or(0) / 4;
    let mut budget = budget_tokens.saturating_sub(overhead_chars / 4);
    let mut kept: Vec<Value> = Vec::new();
    for m in messages.iter().rev() {
        let t = est(m);
        // Always keep the newest message even if it alone blows the budget —
        // sending a too-big current turn is the provider's problem to report,
        // whereas sending nothing is useless.
        if kept.is_empty() || t <= budget {
            budget = budget.saturating_sub(t);
            kept.push(m.clone());
        } else {
            break;
        }
    }
    kept.reverse();
    // Drop a leading tool-result whose parent assistant/tool_calls got trimmed.
    while kept
        .first()
        .and_then(|m| m["role"].as_str())
        .map_or(false, |r| r == "tool")
    {
        kept.remove(0);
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
}
