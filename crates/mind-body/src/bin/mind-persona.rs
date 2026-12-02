//! `mind-persona --instance <slug> [--endpoint rudp://<ip>:<port>]`:
//! one start of the Persona organ (`mind_body::persona::carry`) inside
//! `mind-persona@<instance>`. This reads the process's arguments and
//! environment, the things the library never reads, builds the organs once the brakes allow a turn, and prints the
//! outcome: `dead` when a brake is held; else the drain (`drained: 1 wake, K turns, ended idle, acked through S`), one wake that stays
//! open after its first turn (`persona::live`: it polls the mouth and takes a turn for each line that wakes her, until it is idle or reaches its span or its caps); or `failed: <why>` for a
//! start that read nothing, exit 1. It exits 0 for `dead` and `drained`, and 2 when the arguments or the environment
//! are wrong.
//!
//! The persona flags (`--rooms`, `--operator`, `--minds`, `--self-sender`, or
//! `MIND_PERSONA_ROOMS`, `MIND_PERSONA_OPERATOR`, `MIND_PERSONA_MINDS`,
//! `MIND_PERSONA_SELF_SENDER` and `MIND_PERSONA_MODEL` from the unit's
//! `persona.env`) are parsed first, so a start refuses a configuration the turn will not run on. A released start needs
//! the daemon (`--endpoint` or `HUGINN_ENDPOINT`, her persona door), the mouth (`BIFROST_CHAT_ENDPOINT`,
//! `BIFROST_CHAT_KEY_FILE`), the connector (`MIND_PERSONA_CONNECTOR_ENDPOINT` and the `connector-key` credential) and
//! `STATE_DIRECTORY`, where her trace is `persona-trace.cc`; it reads `MIND_PERSONA_FORGE_URL`, `MIND_PERSONA_TUNING`
//! and `MIND_HEARTBEAT_STATE` as `project` does. Without the connector or the mouth it ends `failed`, touching nothing.
//!
//! `mind-persona trace --instance <slug> [--last N]` prints the newest N (default 20) records of her trace as JSON lines,
//! oldest first. It is read-only. Her agent's `request_tool` receipts are rows there, which is how Self reads them.
//!
//! `mind-persona box-exec --instance <slug>` is her box's side of one shell command (`mind_body::sandbox::serve_box`): run by
//! `mind-box-<m>@.service` as `mind-<m>-box`, it reads one request from the connection on stdin, runs it under the one
//! bubblewrap profile with `STATE_DIRECTORY` as her box's home and `RUNTIME_DIRECTORY` as its scratch, and writes one receipt to
//! stdout. A released start reads `MIND_PERSONA_BOX_SOCKET`, where her agent's shell connects, and keeps her agent's session
//! in `agent-session.cc` beside her trace.
//!
//! `mind-persona project --instance <slug> [--endpoint rudp://<ip>:<port>] [--kind chat|beat|reflection] [--in <room>]
//! [--room <fixture.toml>] [--seed N] [--state <file>] [--told <rows.json>] [--select-only | --renders K
//! [--through projector|persona] [--judge <state-file>]]` is the experiment tool over the Projector and the
//! Persona stage (`mind_body::projection::project`): it prints, as JSON, the packet the Select stage builds from her stored
//! state (or `--state`, checked as a put checks its content, rules P1 to P3; P4 and P5 compare it with the stored document
//! and are not checked), opened by what the trace rows of `--told` tell her, and with `--renders` the Projector's
//! narrations of K successive turns;
//! `--through persona` adds her prose; `--judge` renders a second state too and asks
//! the model which narration came from which. It writes nothing and reads no brake.
//!
//! Live, it reads `MIND_PERSONA_OPERATOR`, `MIND_PERSONA_MINDS` and `MIND_PERSONA_SELF_SENDER` (required), the heartbeat's
//! addressing from `MIND_HEARTBEAT_STATE`, which a run by hand must set as the unit does (`/var/lib/mind-heartbeat/heartbeat.cc`):
//! without it "said to her" knows only her own names, never her projects', and stderr says so before the report. The
//! room comes from the mouth when `BIFROST_CHAT_ENDPOINT` and
//! `BIFROST_CHAT_KEY_FILE` are set; `--in` keeps one room. `--room <fixture>` replaces all of that with a mocked room
//! (`projection::harness::Fixture`): her id, who is who, the messages, the clock and the "last heard from" table. With
//! `--room` and `--state` no daemon and no mouth is needed: without `--endpoint` or `HUGINN_ENDPOINT` none is reached.
//!
//! `mind-persona project --instance <slug> (--batch <plan.toml> | --simulate <plan.toml>) --out <report.md>` runs a plan
//! and writes one Markdown report: a batch of states by scenarios by samples (`harness::batch`), or the swarm's cast taking
//! turns in one simulated room (`harness::simulate`). Each case is one `project`.
//!
//! Her domain (what moved lately in her stewarded repos and her campaigns, map 16.22.2) is read when `MIND_PERSONA_FORGE_URL`
//! names the forge's API root (on Yggdrasil the loopback `http://127.0.0.1:3310`) and a daemon endpoint is given: her
//! mind through that endpoint, which a Persona reaches at her read door, and the forge anonymously. Without either the
//! packet has no domain section and the report says so. A room fixture's `[domain]` replaces both; its `[[read]]` entries record the reads
//! the agent will perform.
//!
//! The tuning is `MIND_PERSONA_TUNING`, else `/etc/gamecult/minds/<instance>/persona-tuning.toml`; renders and plans need
//! `MIND_PERSONA_CONNECTOR_ENDPOINT` (`<loopback ip>:<port>`) and the `connector-key` credential in
//! `CREDENTIALS_DIRECTORY`. Without `--select-only` or `--renders` it renders once.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use eureka_pipeline::Slug;
use eureka_state::HuginnClient;
use mind_body::chat_rudp::{RudpChat, connection_id};
use mind_body::cli::{instance_and_endpoint, instance_and_maybe_endpoint};
use mind_body::control::{CONTROL_ROOT, FileSource, control_path, swarm_path};
use mind_body::persona::{Config, FileTrace, Outcome, Start, carry, trace_lines};
use mind_body::heartbeat::{FileStore, HeartbeatView, Store, own_rooms_among, woken_for};
use mind_body::queue::HuginnMind;
use mind_body::sandbox::{BoxPaths, COMMONS_RW, serve_box};
use mind_body::projection::harness::{Fixture, Harness, batch, fixture_request, simulate, state_file};
use mind_body::projection::{DomainSource, HttpForge, HuginnPersonaSource, KitModel, LiveReads, MindDomain, Model, MouthReader, ReadSource, Organs as ProjectOrgans, PersonaSource, Request as ProjectRequest, TUNING_FILE, TUNING_ROOT, Through, TurnKind, connector_key, project};

const USAGE: &str = "usage: mind-persona --instance <slug> [--endpoint rudp://<ip>:<port>] [--rooms a,b] [--operator id[,id]] [--minds id[,id]] [--self-sender id]";
const TRACE_USAGE: &str = "usage: mind-persona trace --instance <slug> [--last N]";
const BOX_USAGE: &str = "usage: mind-persona box-exec --instance <slug>";
const PROJECT_USAGE: &str = "usage: mind-persona project --instance <slug> [--endpoint rudp://<ip>:<port>] [--kind chat|beat|reflection] [--in <room>] [--room <fixture.toml>] [--seed N] [--state <file>] [--told <rows.json>] [--select-only | --renders K [--through projector|persona] [--judge <state-file>]] | (--batch <plan> | --simulate <plan>) --out <report.md>";
/// How long one call to the mind may take.
const TIMEOUT: Duration = Duration::from_secs(15);
/// How long the mouth may take to answer one read.
const CHAT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the kit may take to answer one Projector or judge turn.
const MODEL_TIMEOUT: Duration = Duration::from_secs(300);

// The binary is the one place that reads the process: its arguments and
// the environment. The library reads neither (clippy.toml, `#![forbid]` in lib.rs).
#[allow(clippy::disallowed_methods, reason = "the binary reads its own arguments and environment, and hands them to the library")]
fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[allow(clippy::disallowed_methods, reason = "the binary reads its own arguments and environment, and hands them to the library")]
fn run() -> Result<Outcome> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (config, rest) = Config::from_args_and_env(&args, setting, USAGE)?;
    let (instance, endpoint) = instance_and_endpoint(&rest, setting("HUGINN_ENDPOINT"), USAGE)?;
    let control = FileSource::new(control_path(Path::new(CONTROL_ROOT), &instance)?);
    let swarm = FileSource::new(swarm_path(Path::new(CONTROL_ROOT)));
    Ok(carry(&control, &swarm, &instance, || start(config, &instance, endpoint)))
}

/// The organs of a released start: built only when the brakes allow a turn, each from the unit's environment.
fn start(config: Config, instance: &Slug, endpoint: SocketAddr) -> Result<Start<RudpChat>> {
    let chat = chat(instance)?.ok_or_else(|| anyhow!("BIFROST_CHAT_ENDPOINT and BIFROST_CHAT_KEY_FILE are not set"))?;
    let connector: SocketAddr = required("MIND_PERSONA_CONNECTOR_ENDPOINT")?.parse().map_err(|_| anyhow!("MIND_PERSONA_CONNECTOR_ENDPOINT is not <ip>:<port>"))?;
    let model = Rc::new(KitModel::open(connector, connector_key(&credentials_directory()?)?, &instance.0, MODEL_TIMEOUT)?);
    let client = || HuginnClient::new(endpoint, instance.clone(), TIMEOUT);
    let forge = setting("MIND_PERSONA_FORGE_URL");
    Ok(Start {
        config,
        persona: Box::new(HuginnPersonaSource::new(client())),
        chat,
        trace: Box::new(FileTrace::new(state_directory()?.join("persona-trace.cc"))),
        addressing: setting("MIND_HEARTBEAT_STATE").map(|path| Box::new(FileStore::new(path)) as Box<dyn HeartbeatView>),
        model: Box::new(model.clone()),
        agent: Box::new(model),
        domain: forge.as_deref().map(|forge| Box::new(MindDomain::new(client(), HttpForge::new(forge))) as Box<dyn DomainSource>),
        reads: Some(Box::new(LiveReads::new(client(), forge.as_deref().map(HttpForge::new)))),
        tuning: tuning_of(instance),
        session: state_directory()?.join("agent-session.cc"),
        box_socket: PathBuf::from(required("MIND_PERSONA_BOX_SOCKET")?),
        clock: Box::new(chrono::Utc::now),
        pause: Box::new(std::thread::sleep),
    })
}

/// The unit's state directory: the first of `STATE_DIRECTORY`'s entries.
fn state_directory() -> Result<PathBuf> {
    let directory = required("STATE_DIRECTORY")?;
    Ok(PathBuf::from(directory.split(':').next().unwrap_or_default()))
}

/// Her trace: the unit's state directory, `persona-trace.cc`.
fn trace_of() -> Result<FileTrace> {
    Ok(FileTrace::new(state_directory()?.join("persona-trace.cc")))
}

/// `box-exec --instance <slug>`: one command in her box, run by `mind-box-<m>@.service` as `mind-<m>-box` with the connection
/// as stdin and stdout. Her box's home is the unit's `STATE_DIRECTORY`, its scratch the unit's `RUNTIME_DIRECTORY`, and the
/// commons data dirs are bound writable (`sandbox::COMMONS_RW`).
fn run_box_exec(args: &[String]) -> Result<()> {
    match args {
        [flag, _instance] if flag == "--instance" => {}
        _ => bail!("{BOX_USAGE}"),
    }
    let (home, scratch) = (state_directory()?, PathBuf::from(required("RUNTIME_DIRECTORY")?.split(':').next().unwrap_or_default()));
    let commons: Vec<&Path> = COMMONS_RW.iter().map(Path::new).collect();
    serve_box(std::io::stdin().lock(), std::io::stdout().lock(), &BoxPaths { home: &home, scratch: &scratch, extra_rw: &commons })?;
    Ok(())
}

/// The tuning file: `MIND_PERSONA_TUNING`, else the installed one.
fn tuning_of(instance: &Slug) -> PathBuf {
    setting("MIND_PERSONA_TUNING").map_or_else(|| Path::new(TUNING_ROOT).join(&instance.0).join(TUNING_FILE), PathBuf::from)
}

/// The mouth, when the environment names it.
fn chat(instance: &Slug) -> Result<Option<RudpChat>> {
    match (setting("BIFROST_CHAT_ENDPOINT"), setting("BIFROST_CHAT_KEY_FILE")) {
        (Some(endpoint), Some(_)) => {
            let endpoint: SocketAddr = endpoint.strip_prefix("rudp://").and_then(|address| address.parse().ok()).ok_or_else(|| anyhow!("BIFROST_CHAT_ENDPOINT is not rudp://<ip>:<port>"))?;
            Ok(Some(RudpChat::new(endpoint, connection_id(&credential("BIFROST_CHAT_KEY_FILE")?), instance.0.clone(), CHAT_TIMEOUT)))
        }
        _ => Ok(None),
    }
}

/// `trace --instance <slug> [--last N]`: the newest records of her trace, as JSON lines.
fn run_trace(args: &[String]) -> Result<String> {
    let (mut instance, mut last) = (None, 20usize);
    let mut given = args.iter();
    while let Some(flag) = given.next() {
        let mut value = || given.next().cloned().ok_or_else(|| anyhow!("{TRACE_USAGE}"));
        match flag.as_str() {
            "--instance" => instance = Some(value()?),
            "--last" => last = value()?.parse().map_err(|_| anyhow!("{TRACE_USAGE}"))?,
            _ => bail!("{TRACE_USAGE}"),
        }
    }
    instance.ok_or_else(|| anyhow!("{TRACE_USAGE}"))?;
    Ok(trace_lines(&trace_of()?, last)?.join("\n"))
}

fn required(name: &str) -> Result<String> {
    setting(name).ok_or_else(|| anyhow!("{name} is not set"))
}

/// The text of the credential file named by `name`; never echoed.
fn credential(name: &str) -> Result<String> {
    std::fs::read_to_string(required(name)?).with_context(|| format!("the file named by {name} could not be read"))
}

/// The rows she is told, from a file (`--told`): a JSON array of trace rows, as `mind-persona trace` prints them.
fn rows_file(path: &Path) -> Result<Vec<serde_json::Value>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("{} could not be read", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not a JSON array of trace rows", path.display()))
}

/// The credentials directory systemd hands the unit; its absence names the variable.
#[allow(clippy::disallowed_methods, reason = "the binary reads its own environment, and hands it to the library")]
fn credentials_directory() -> Result<PathBuf> {
    std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from).ok_or_else(|| anyhow!("CREDENTIALS_DIRECTORY is not set"))
}

fn run_project(args: &[String]) -> Result<String> {
    let (mut kind, mut here, mut fixture, mut seed, mut state, mut renders, mut select_only, mut judge, mut through) = (None, None, None, None, None, None, false, None, Through::Projector);
    let (mut batch_plan, mut simulate_plan, mut out, mut told, mut rest) = (None, None, None, None, Vec::new());
    let mut given = args.iter();
    while let Some(flag) = given.next() {
        let mut value = || given.next().cloned().ok_or_else(|| anyhow!("{PROJECT_USAGE}"));
        match flag.as_str() {
            "--kind" => {
                kind = Some(match value()?.as_str() {
                    "chat" => TurnKind::Chat,
                    "beat" => TurnKind::Beat,
                    "reflection" => TurnKind::Reflection,
                    _ => bail!("{PROJECT_USAGE}"),
                })
            }
            "--in" => here = Some(value()?),
            "--room" => fixture = Some(Fixture::load(Path::new(&value()?))?),
            "--seed" => seed = Some(value()?.parse::<u64>().map_err(|_| anyhow!("{PROJECT_USAGE}"))?),
            "--state" => state = Some(value()?),
            "--told" => told = Some(value()?),
            "--renders" => renders = Some(value()?.parse::<usize>().ok().filter(|k| *k > 0).ok_or_else(|| anyhow!("{PROJECT_USAGE}"))?),
            "--judge" => judge = Some(value()?),
            "--through" => {
                through = match value()?.as_str() {
                    "projector" => Through::Projector,
                    "persona" => Through::Persona,
                    _ => bail!("{PROJECT_USAGE}"),
                }
            }
            "--batch" => batch_plan = Some(PathBuf::from(value()?)),
            "--simulate" => simulate_plan = Some(PathBuf::from(value()?)),
            "--out" => out = Some(PathBuf::from(value()?)),
            "--select-only" => select_only = true,
            "--instance" | "--endpoint" => rest.extend([flag.clone(), value()?]),
            _ => bail!("{PROJECT_USAGE}"),
        }
    }
    let planned = batch_plan.is_some() || simulate_plan.is_some();
    // A plan carries its own states, rooms, seeds and stage; a fixture carries its own kind and room.
    if (select_only && (renders.is_some() || judge.is_some() || through != Through::Projector))
        || (batch_plan.is_some() && simulate_plan.is_some())
        || (planned && (out.is_none() || fixture.is_some() || state.is_some() || told.is_some() || kind.is_some() || here.is_some() || seed.is_some() || renders.is_some() || judge.is_some() || select_only || through != Through::Projector))
        || (!planned && out.is_some())
        || (fixture.is_some() && (kind.is_some() || here.is_some()))
    {
        bail!("{PROJECT_USAGE}");
    }
    let (instance, address) = instance_and_maybe_endpoint(&rest, setting("HUGINN_ENDPOINT"), PROJECT_USAGE)?;
    let tuning = tuning_of(&instance);
    // Her stored state is asked only when no state is given; with a state file no daemon is needed or reached.
    let persona = address.map(|address| HuginnPersonaSource::new(HuginnClient::new(address, instance.clone(), TIMEOUT)));
    let renders = if select_only || planned { None } else { Some(renders.unwrap_or(1)) };
    let model = if renders.is_some() || planned {
        let endpoint: SocketAddr = required("MIND_PERSONA_CONNECTOR_ENDPOINT")?.parse().map_err(|_| anyhow!("MIND_PERSONA_CONNECTOR_ENDPOINT is not <ip>:<port>"))?;
        Some(KitModel::open(endpoint, connector_key(&credentials_directory()?)?, &instance.0, MODEL_TIMEOUT)?)
    } else {
        None
    };
    let harness = Harness { instance: instance.0.clone(), persona: persona.as_ref().map(|persona| persona as &dyn PersonaSource), model: model.as_ref().map(|model| model as &dyn Model), tuning };
    if let Some(out) = out {
        let report = match (&batch_plan, &simulate_plan) {
            (Some(plan), _) => batch(&harness, plan)?,
            (_, Some(plan)) => simulate(&harness, plan)?,
            _ => unreachable!("a plan was given"),
        };
        std::fs::write(&out, &report).with_context(|| format!("the report {} could not be written", out.display()))?;
        return Ok(format!("wrote {} ({} bytes)", out.display(), report.len()));
    }
    let state = state.map(|path| state_file(Path::new(&path), &instance.0)).transpose()?;
    let judge = judge.map(|path| state_file(Path::new(&path), &instance.0)).transpose()?;
    let told: Vec<serde_json::Value> = told.map(|path| rows_file(Path::new(&path))).transpose()?.unwrap_or_default();
    let seed_now = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default();
    if let Some(fixture) = &fixture {
        // The fixture is the room, the clock and who is who: no mouth, no heartbeat table, no persona.env.
        let organs = ProjectOrgans { persona: harness.persona, chat: Some(fixture), addressing: fixture.addressee(), model: harness.model, domain: fixture.domain(), reads: fixture.reads() };
        let request = ProjectRequest { judge_against: judge, told: told.clone(), ..fixture_request(&harness, fixture, state, seed.unwrap_or(seed_now), renders, through) };
        return Ok(serde_json::to_string_pretty(&project(&organs, &request, fixture.now)?)?);
    }
    let chat = chat(&instance)?;
    let heartbeat = setting("MIND_HEARTBEAT_STATE").map(FileStore::new);
    // Her domain: her mind through the endpoint given (her read door, for a Persona) and the forge, both read-only.
    let domain = match (address, setting("MIND_PERSONA_FORGE_URL")) {
        (Some(address), Some(forge)) => Some(MindDomain::new(HuginnClient::new(address, instance.clone(), TIMEOUT), HttpForge::new(&forge))),
        _ => None,
    };
    // Her own rooms, as the heartbeat reads them: the rooms the mouth names for a repo she stewards. An unread mind or mouth is
    // said in the report, not read as no rooms.
    let (own, own_unread) = match (address, &chat) {
        (Some(address), Some(chat)) => match chat.pending() {
            Ok(pending) => match own_rooms_among(&HuginnMind::new(HuginnClient::new(address, instance.clone(), TIMEOUT)), pending.deliveries.iter().map(|delivery| delivery.room_alias.as_str())) {
                Ok(rooms) => (rooms, None),
                Err(error) => (vec![], Some(format!("her stewardships unread: {error}"))),
            },
            Err(error) => (vec![], Some(format!("the mouth's pending unread: {error}"))),
        },
        _ => (vec![], None),
    };
    // The lines the heartbeat woke her for, from its handled keys; an unread state is said in the report, not read as none.
    let (woken, woken_unread) = match heartbeat.as_ref().map(Store::load) {
        Some(Ok(state)) => (state.map(|state| woken_for(&state, &instance.0)).unwrap_or_default(), None),
        Some(Err(error)) => (vec![], Some(format!("the heartbeat state unread: {error}"))),
        None => (vec![], None),
    };
    // Her reads by intent (map 16.22.3): her mind through the same endpoint, the forge when it is named, the web.
    let reads = address.map(|address| LiveReads::new(HuginnClient::new(address, instance.clone(), TIMEOUT), setting("MIND_PERSONA_FORGE_URL").map(|forge| HttpForge::new(&forge))));
    let organs = ProjectOrgans {
        persona: harness.persona,
        chat: chat.as_ref().map(|chat| chat as &dyn MouthReader),
        addressing: heartbeat.as_ref().map(|store| store as &dyn HeartbeatView),
        model: harness.model,
        domain: domain.as_ref().map(|domain| domain as &dyn DomainSource),
        reads: reads.as_ref().map(|reads| reads as &dyn ReadSource),
    };
    let request = ProjectRequest {
        instance: instance.0.clone(),
        kind: kind.unwrap_or(TurnKind::Beat),
        state,
        rooms: here.into_iter().collect(),
        seed: seed.unwrap_or(seed_now),
        renders,
        judge_against: judge,
        operators: setting("MIND_PERSONA_OPERATOR").map(|ids| ids.split(',').map(str::to_owned).collect()).unwrap_or_default(),
        minds: setting("MIND_PERSONA_MINDS").map(|ids| ids.split(',').map(str::to_owned).collect()).unwrap_or_default(),
        own_sender: required("MIND_PERSONA_SELF_SENDER")?,
        tuning: harness.tuning.clone(),
        through,
        last_heard: vec![],
        recent: vec![],
        own_rooms: own,
        woken_for: woken,
        told,
        tools: vec![],
        last_wake: None,
        records: vec![],
    };
    let mut report = project(&organs, &request, chrono::Utc::now())?;
    if let Some(unread) = own_unread {
        report["own_rooms_unread"] = unread.into();
    }
    if let Some(unread) = woken_unread {
        report["woken_for_unread"] = unread.into();
    }
    let addressing = &report["addressing"];
    // The addressing source is what decides "said to her": said first, where a person running this by hand sees it.
    eprintln!(
        "mind-persona project: addressing from {} ({}); table written {}",
        addressing["source"].as_str().unwrap_or("?"),
        addressing["why"].as_str().unwrap_or("?"),
        addressing["age_minutes"].as_i64().map_or_else(|| "never".to_owned(), |minutes| format!("{minutes} min ago")),
    );
    Ok(serde_json::to_string_pretty(&report)?)
}

#[allow(clippy::disallowed_methods, reason = "the binary reads its own arguments")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("project") {
        match run_project(&args[1..]) {
            Ok(report) => println!("{report}"),
            Err(error) => {
                eprintln!("mind-persona project: {error:#}");
                std::process::exit(2);
            }
        }
        return;
    }
    if args.first().map(String::as_str) == Some("box-exec") {
        if let Err(error) = run_box_exec(&args[1..]) {
            eprintln!("mind-persona box-exec: {error:#}");
            std::process::exit(2);
        }
        return;
    }
    if args.first().map(String::as_str) == Some("trace") {
        match run_trace(&args[1..]) {
            Ok(lines) => println!("{lines}"),
            Err(error) => {
                eprintln!("mind-persona trace: {error:#}");
                std::process::exit(2);
            }
        }
        return;
    }
    match run() {
        Ok(outcome) => {
            println!("{outcome}");
            if matches!(outcome, Outcome::Failed(_)) {
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("mind-persona: {error:#}");
            std::process::exit(2);
        }
    }
}
