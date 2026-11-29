//! One wake (map 16.38.2, items 3 and 4): the Projector once and the Persona once over every waking room. The drain, the
//! harness and the simulator all take their wake here, so what the simulator tests is the wake the Minds take.
//!
//! The Projector's packet is built for the turn's room, the room of the oldest waking line (`Request::rooms`, first); every
//! other waking room is an arrival in it (who, where and when, never the words), and the Persona reads all of their lines
//! verbatim. The Persona is asked for her inner voice alone: nothing she writes is read for an act, so what she says and
//! does in the world is not decided here. The stream this wake makes (`Waked::narration`, `Waked::prose`) is what the Interpreter
//! reads for her state and what the agent acts from; neither is called from here.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::{Organs, Request, Through, project};

/// A call that gave no answer, and whether the connector's typed kind made it an outage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fault {
    pub reason: String,
    pub outage: bool,
}

/// What one wake made. A failed wake has no stream and says which call failed.
#[derive(Debug)]
pub(crate) struct Waked {
    /// The Projector's narration of the packet, when its call answered.
    pub narration: Option<String>,
    /// Her prose over it, when the Persona's call answered.
    pub prose: Option<String>,
    /// What each call cost: `{projector, persona}`, as the connector reported it.
    pub usage: Value,
    pub failed: Option<Fault>,
    /// The event of each line of the other waking rooms the Persona was shown (what fit `heard_bytes`): the lines of those rooms she did not see are not
    /// held by this wake.
    pub elsewhere_shown: Vec<String>,
    /// The whole report of the render, the packet included.
    pub report: Value,
}

/// One wake: `request` is run as one render through the Persona, so the model is asked exactly twice. A setup fault (her
/// tuning, her own id) is an error and no call's failure.
pub(crate) fn wake(organs: &Organs, request: &Request, now: DateTime<Utc>) -> Result<Waked> {
    let request = Request { renders: Some(1), through: Through::Persona, judge_against: None, ..request.clone() };
    let report = project(organs, &request, now)?;
    let render = &report["renders"][0];
    let persona = &render["persona"];
    let failed = [render, persona].into_iter().find(|part| part.get("failed").is_some()).map(|part| Fault { reason: part["failed"].as_str().unwrap_or_default().to_owned(), outage: part["outage"] == true });
    Ok(Waked {
        narration: render["narration"].as_str().map(str::to_owned),
        prose: persona["prose"].as_str().map(str::to_owned),
        usage: json!({ "projector": render["usage"], "persona": persona["usage"] }),
        failed,
        elsewhere_shown: report["packet"]["shown_from_other_rooms"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
        report,
    })
}
