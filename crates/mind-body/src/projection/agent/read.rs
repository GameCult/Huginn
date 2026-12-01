//! `read` (map 16.38.5): a GameCult repo, file, pull request or commit from the forge, a recall over her own mind through her
//! persona door, a campaign's rulings, or a plain-HTTP web page. Code performs it (`ReadSource`); the receipt carries what was
//! read, its size and its text clipped, or the failure's words with status `error`, never an `ok` with nothing in it. The
//! forge is read here and only here: her box's fence admits the public internet and nothing on this host.

use chrono::{DateTime, Utc};
use model_connector::ToolDefinition;
use serde::Deserialize;
use serde_json::json;

use super::{Executor, Receipt, Status, arguments};
use crate::projection::narrate::ToolCall;
use crate::projection::read::{ReadRequest, ReadSource, clipped};

/// The most bytes of a read's text the receipt carries.
pub(crate) const READ_TEXT_BYTES: usize = 12 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    kind: String,
    target: String,
}

/// The `read` executor: `source` performs the read; `since` opens a campaign read's window (her last wake).
pub struct Read<'a> {
    pub source: Option<&'a dyn ReadSource>,
    pub since: DateTime<Utc>,
}

impl Executor for Read<'_> {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "read".into(),
            description: "Read something and get its text in the receipt. kind `repo`: a GameCult repo on the forge, as `GameCult/Name`, `GameCult/Name/path/to/file`, `GameCult/Name#12` (a pull request), `GameCult/Name@sha` (a commit) or `GameCult/Name?q=words` (a search); the forge is reached only through this tool, never from the shell. kind `mind`: a recall over her own mind by these words. kind `campaign`: what was ruled lately in a campaign, by its slug. kind `web`: a plain http:// page.".into(),
            parameters_json: json!({ "type": "object", "properties": { "kind": { "type": "string", "enum": ["repo", "mind", "campaign", "web"] }, "target": { "type": "string" } }, "required": ["kind", "target"], "additionalProperties": false }).to_string(),
        }]
    }

    fn run(&self, call: &ToolCall) -> Receipt {
        let args: Args = match arguments(call) {
            Ok(args) => args,
            Err(receipt) => return receipt,
        };
        let request = match ReadRequest::from_target(&args.kind, &args.target) {
            Ok(request) => request,
            Err(why) => return Receipt::new("read", Status::Refused, json!({ "kind": args.kind, "target": args.target, "why": why })),
        };
        let Some(source) = self.source else {
            return Receipt::new("read", Status::Refused, json!({ "kind": args.kind, "target": args.target, "why": "nothing can be read from here" }));
        };
        match source.read(&request, self.since) {
            Ok(text) => Receipt::new("read", Status::Ok, json!({ "kind": args.kind, "target": args.target, "bytes": text.len(), "text": clipped(&text, READ_TEXT_BYTES) })),
            Err(failure) => Receipt::new("read", Status::Error, json!({ "kind": args.kind, "target": args.target, "failure": failure, "why": failure.words() })),
        }
    }
}
