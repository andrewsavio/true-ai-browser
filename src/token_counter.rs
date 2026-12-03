//! Token budgets for serialized semantic snapshots.

/// Upper bound measured with the o200k_base encoding.
pub const SNAPSHOT_TOKEN_CEILING: usize = 1_500;

/// Reserve two thirds of the agent's remaining context for other messages and work.
pub fn snapshot_budget(remaining_context: usize) -> usize {
    (remaining_context / 3).min(SNAPSHOT_TOKEN_CEILING)
}

pub fn count_tokens(json: &str) -> usize {
    tiktoken_rs::o200k_base_singleton()
        .encode_ordinary(json)
        .len()
}
