//! `request_tool` (map 16.38.5): a missing affordance, recorded for Self. The receipt row in her trace is the record; Self reads
//! it with `mind-persona trace`. Nothing else happens, and the receipt says so.

use model_connector::ToolDefinition;
use serde::Deserialize;
use serde_json::json;

use super::{Executor, Receipt, Status, arguments};
use crate::projection::narrate::ToolCall;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    what: String,
    why: String,
}

pub struct RequestTool;

impl Executor for RequestTool {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "request_tool".into(),
            description: "Ask for a tool she lacks: what it would do and why she needs it. It is recorded for Self to read; nothing happens now.".into(),
            parameters_json: json!({ "type": "object", "properties": { "what": { "type": "string" }, "why": { "type": "string" } }, "required": ["what", "why"], "additionalProperties": false }).to_string(),
        }]
    }

    fn run(&self, call: &ToolCall) -> Receipt {
        match arguments::<Args>(call) {
            Ok(args) if !args.what.trim().is_empty() => Receipt::new("request_tool", Status::Ok, json!({ "what": args.what.trim(), "why": args.why.trim(), "note": "recorded for Self, who reads it later; nothing happens now" })),
            Ok(_) => Receipt::new("request_tool", Status::Refused, json!({ "why": "it names no tool" })),
            Err(receipt) => receipt,
        }
    }
}
