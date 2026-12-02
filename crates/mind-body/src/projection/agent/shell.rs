//! `shell` (map 16.38.5, 16.38.17): one command in her box. The drain never runs it: it connects to her box socket
//! (`mind-box-<m>.socket`), writes one request and reads one receipt to its end. `mind-persona box-exec` answers, as
//! `mind-<m>-box`, under the one bubblewrap profile (`sandbox::run_box`). The receipt is the box's, passed through with its tool
//! and status checked; a box that does not answer in time, or answers nothing a receipt can be read from, is status `error`.

use std::path::PathBuf;
use std::time::Duration;

use model_connector::ToolDefinition;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Executor, Receipt, Status, arguments};
use crate::projection::narrate::ToolCall;
use crate::projection::select::clip;
use crate::sandbox::{TAIL_BYTES, TIMEOUT_MAX_S};

/// How much longer than the command's own timeout the drain waits for the box's answer.
const ANSWER_GRACE_S: u64 = 10;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    command: String,
    #[serde(default)]
    timeout_s: Option<u64>,
}

/// The `shell` executor: `socket` is her box's door.
pub struct Shell {
    pub socket: PathBuf,
}

impl Executor for Shell {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "shell".into(),
            description: format!("Run one command with /bin/sh in her own box: a Linux sandbox whose home is hers and persists, with /opt/commons/handoff and /opt/commons/cast-art writable and the rest of /opt/commons read-only. It reaches the public internet and nothing on this host: read the forge and her mind with the `read` tool. `timeout_s` is at most {TIMEOUT_MAX_S}. The receipt carries the exit code, the tails of stdout and stderr, and the files it wrote."),
            parameters_json: json!({ "type": "object", "properties": { "command": { "type": "string" }, "timeout_s": { "type": "integer", "minimum": 1, "maximum": TIMEOUT_MAX_S } }, "required": ["command"], "additionalProperties": false }).to_string(),
        }]
    }

    fn run(&self, call: &ToolCall) -> Receipt {
        let args: Args = match arguments(call) {
            Ok(args) => args,
            Err(receipt) => return receipt,
        };
        let timeout_s = args.timeout_s.unwrap_or(30).clamp(1, TIMEOUT_MAX_S);
        let request = json!({ "command": args.command, "timeout_s": timeout_s });
        let receipt = match ask(&self.socket, &request, Duration::from_secs(timeout_s + ANSWER_GRACE_S)) {
            Ok(answer) => passed_through(&answer),
            Err(why) => Receipt::new("shell", Status::Error, json!({ "why": why })),
        };
        // The receipt names the command it answers, so what her trace holds says what was run, not only what came back. It is bounded as its output is.
        let mut fields = receipt.fields().clone();
        fields.insert("command".to_owned(), json!(clip(&args.command, TAIL_BYTES)));
        Receipt::new("shell", receipt.status(), Value::Object(fields))
    }
}

/// The box's receipt as hers: its status, read from what the box said, and every other field it carries. One without its tool or
/// status is no receipt.
fn passed_through(answer: &[u8]) -> Receipt {
    let Ok(Value::Object(mut fields)) = serde_json::from_slice::<Value>(answer) else {
        return Receipt::new("shell", Status::Error, json!({ "why": "the box did not answer" }));
    };
    let status = match (fields.remove("tool"), fields.remove("status")) {
        (Some(tool), Some(status)) if tool == "shell" => match status.as_str() {
            Some("ok") => Status::Ok,
            Some("error") => Status::Error,
            _ => return Receipt::new("shell", Status::Error, json!({ "why": "the box's answer carried no status it may give" })),
        },
        _ => return Receipt::new("shell", Status::Error, json!({ "why": "the box's answer was not a shell receipt" })),
    };
    Receipt::new("shell", status, Value::Object(fields))
}

/// One request to the box and its whole answer, within `wait`.
#[cfg(unix)]
fn ask(socket: &std::path::Path, request: &Value, wait: Duration) -> Result<Vec<u8>, String> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(socket).map_err(|_| "the box could not be reached".to_owned())?;
    stream.set_read_timeout(Some(wait)).and_then(|()| stream.set_write_timeout(Some(wait))).map_err(|_| "the box could not be reached".to_owned())?;
    stream.write_all(request.to_string().as_bytes()).and_then(|()| stream.shutdown(std::net::Shutdown::Write)).map_err(|_| "the box did not take the command".to_owned())?;
    let mut answer = Vec::new();
    match stream.take(1024 * 1024).read_to_end(&mut answer) {
        Ok(_) => Ok(answer),
        Err(fault) if matches!(fault.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Err("box did not answer".to_owned()),
        Err(_) => Err("the box's answer broke off".to_owned()),
    }
}

#[cfg(not(unix))]
fn ask(_: &std::path::Path, _: &Value, _: Duration) -> Result<Vec<u8>, String> {
    Err("there is no box on this platform".to_owned())
}
