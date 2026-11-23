//! The commit's applier (map 16.35.3, section 4.4): the one path by which a turn changes her state. The Interpreter
//! never writes state; its decision carries typed proposals (`Proposal`) under `state`, and the commit applies each as a
//! delta to her state as it stands at commit, or refuses it with a typed reason (`Refusal`) the report keeps. Self and
//! Life put from outside (`persona-only-state-writers-self-and-life`).
//!
//! No proposal kind exists yet: what she says she will do, what someone asked of her, and whom she owes an answer are
//! not state (ruling `persona-memory-not-machinery`, map 16.35). The memory rows (`remember`, `resolve`) are the next
//! kinds (map 16.35.4, T4), and they are added here, with no second path. A failed turn applies nothing.
//!
//! The simulator applies each turn's record to each Mind's in-run state copy; live, C3c's commit applies the same record
//! before its put.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One state change the Interpreter proposes, named by its kind on the wire. None is built: every proposal is refused
/// `NotAProposal` until the memory rows land (map 16.35.12, T4).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) enum Proposal {}

/// Why the commit applied nothing of a proposal: what the report says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refusal {
    /// Not a proposal the contract names.
    NotAProposal,
}

/// What the commit did with one turn's proposals: the proposals it refused, with why.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(crate) struct Applied {
    pub refused: Vec<Value>,
}

/// The one applier: her state with one turn's proposals applied, and what was refused. A failed turn applies nothing.
pub(crate) fn apply(state: &Value, record: &Value) -> (Value, Applied) {
    let mut applied = Applied::default();
    if record.get("failed").is_some() || record["interpreter"].get("failed").is_some() {
        return (state.clone(), applied);
    }
    for raw in record["interpreter"]["state"].as_array().into_iter().flatten() {
        match serde_json::from_value::<Proposal>(raw.clone()) {
            Ok(proposal) => match proposal {},
            Err(_) => applied.refused.push(json!({ "proposal": raw, "reason": Refusal::NotAProposal })),
        }
    }
    (state.clone(), applied)
}

#[cfg(test)]
mod tests;
