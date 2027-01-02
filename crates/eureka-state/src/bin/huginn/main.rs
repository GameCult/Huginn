//! `huginn`: the agents' door to Huginn's mind, as shell commands.
//!
//! A caller of `HuginnClient` and nothing else. It owns argument parsing, the
//! strict decode of agent-written JSON into the leaf's types (`door`), the
//! recipe selections (`recipes`), the text rendering (`render`), the exit code
//! and the read-back after an admission. It owns no state, writes no file and
//! reads no configuration but these environment variables: `EUREKA_INSTANCE`
//! names the mind and `HUGINN_ENDPOINT` (`rudp://host:port`) the daemon that
//! holds it. The admitting verbs take `--session`, else `HUGINN_SESSION`. Each call is a new process; there is no retry inside it, the
//! caller's rule retries `Unavailable` once.
//!
//! Answers go to stdout and the exit code says what the answer was: 0 answered,
//! 1 the mind said no (a refusal, a conflict, an absent document). Troubles go
//! to stderr as `<Code>: <detail>`: 2 the call is wrong, 3 Unavailable, 4 no
//! answer and a retry cannot help, 5 the read-back after a committed admission
//! differs from what was sent or the verification walk of `import` finds a difference, 6 `admit` held the batch once (`admit_hold`). `import` also
//! exits 1 when the campaign is not moved to this mind or this mind holds records of its own under it, and 4 when the history cannot be replayed whole.

mod admit_hold;
mod chat;
mod config;
mod door;
mod import;
mod near;
mod persona;
mod recall;
mod recipes;
mod render;
mod schema;
mod trouble;

use std::cell::{Cell, RefCell};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::process::ExitCode;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use cultnet_rs::{PROJECTION_DOCUMENT, Selection};
use eureka_state::hold;
use huginn_mind::eureka_pipeline::{
    Label, Line, MemoryOrigin, OrgRepo, Para, PipelineDocument, PipelineFollowUp, PipelineKind, PipelineRef, Short, Slug,
    pipeline_key,
};
use huginn_mind::{
    ACTIVITY_REPOS_MAX, BATCH_MAX, ChatQuery, ChatWindowQuery, FACE_NOTICE_ANSWERS_MAX, FACE_NOTICE_TEXT_MAX,
    FaceNoticeTarget, Faculty, HuginnMindRequest, HuginnMindResponse, MindRefusal, NotifyFaceOutcome,
    PipelineAdmissionBatch, PipelineAdmissionOutcome, PipelineFacts, PipelinePageItems, PipelineProvenance,
    PipelineSelectionPage, PipelineStatus, RegisterSelfOutcome, SELF_SESSION_REPOS_MAX, SELF_SESSION_ROOMS_MAX,
    SemanticQuery, SourceQuery, UnregisterSelfOutcome,
    face_notice::validate_room_target,
    self_session::validate_conversation_id,
};
use serde::Serialize;
use serde_json::Value;

use config::{Settings, TOOL};
use recipes::Recipe;
use trouble::Trouble;

/// The page size when a selection names none.
const DEFAULT_LIMIT: u32 = 50;
/// The whole near-neighbour check of `admit`, all its queries together; it fails open when this runs out.
const HOLD_CHECK: Duration = Duration::from_secs(10);
/// The neighbours `--near` asks for when `--top-k` is not given.
const DEFAULT_TOP_K: u32 = 10;
const DEFAULT_WINDOW: u32 = 10;

const ADMIT_HELP: &str = "\
The file is a JSON array of 1 to 64 documents, each {\"kind\": <kind>, \"value\": {...}}, or - for stdin; one document object alone is a batch of one. \
`huginn schema` lists the kinds and `huginn schema <kind>` prints a value's JSON Schema. \
Every key the schema does not know is refused (exit 2) with its path; nothing is sent. \
After Committed or AlreadyAdmitted the batch is read back and compared with what was sent: `read back <n> equal`, or exit 5 with the ids and field paths that differ. A batch whose rulings or questions have in-force neighbours is held once: exit 6, the neighbours printed with a token, nothing sent. Run the same command with --seen <token> to admit it; a batch or --agent that changed needs a new token (a wrong one is exit 2).";

const IMPORT_HELP: &str = "Reads the giver's mind (it sends Query alone) and admits its receipts for the campaign into this one, one batch per source receipt, in order, each naming the giver's receipt in imported_from. It refuses unless the campaign is moved to this mind (exit 1), and when this mind already holds records under the campaign that it did not import from the giver, except follow-ups and ideas it admitted after the import began, which stay in place and are named (exit 1). A rerun after any stop resumes at the first batch this mind does not hold; it prints `imported <campaign> from <instance>: ... verified` only after comparing every document it holds with the giver's (exit 5 if one differs). Until it prints imported, this mind writes nothing else under the campaign; a write that collides stops the import with the refusal (exit 1). Exit 3 Unavailable (rerun), 4 the history cannot be replayed whole (a receipt over 64 documents, too many external referents, a receipt held in part). Only a Self run can run it: a Persona's traffic to a peer's huginn port is fenced.";

#[derive(Parser, Debug)]
#[command(name = "huginn", about = "Huginn's mind: whoami, view, query, recipes, persona, activity, escalate, notify-face, face-notices, face-inbox, register-self, unregister-self, self-sessions, admit, import, recall, schema", arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum ChatCommand {
    /// Chunks of the indexed rooms, each citing its room,
    /// event ids and times. With texts, ranked by meaning; with none, a listing
    /// oldest first, at most --top-k, ending in the `--after` to continue from.
    Search {
        /// Up to eight topics to find; the ranked lists of several are fused.
        #[arg(num_args = 0..=8)]
        texts: Vec<String>,
        /// Only this room: an id (`!abc:gamecult.org`) or a canonical alias
        /// (`#swarm:gamecult.org`). Repeat for several.
        #[arg(long = "room")]
        rooms: Vec<String>,
        /// From this instant: an RFC 3339 time, or an age such as 6h or 2d.
        #[arg(long)]
        after: Option<String>,
        /// Until this instant, as --after.
        #[arg(long)]
        before: Option<String>,
        /// How many chunks (default 10, at most 50).
        #[arg(long)]
        top_k: Option<u32>,
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// One indexed message and the messages around it in the same room, by the
    /// event id a chat hit cites. Read from the index, so a removed message is
    /// refused, not shown.
    Window {
        /// The event id, beginning `$`.
        event_id: String,
        /// Messages before it (default 10, at most 50).
        #[arg(long)]
        before: Option<u32>,
        /// Messages after it (default 10, at most 50).
        #[arg(long)]
        after: Option<u32>,
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Who this process acts for and whether the daemon answers.
    Whoami,
    /// Read one document by id, with its admission facts and status.
    View {
        /// The document's id: <root>:<kind>:<local>.
        id: String,
        /// Print only the {kind, value} JSON, which `admit` accepts back.
        #[arg(long)]
        raw: bool,
    },
    /// Query the mind with a CultNet selection.
    Query {
        /// The selection JSON, @<file>, or - for stdin.
        selection: String,
        /// Rank by nearness to this text instead of ordering by key.
        #[arg(long)]
        near: Option<String>,
        /// How many neighbours (default 10).
        #[arg(long, requires = "near")]
        top_k: Option<u32>,
        /// Print each item as `view` does.
        #[arg(long)]
        documents: bool,
    },
    /// Search the public forge repos' code and docs by meaning.
    Sources {
        /// What to find, in words: one to eight texts. Each is a topic; the
        /// ranked lists of several are fused, so a brief with many topics
        /// retrieves by every one.
        #[arg(required = true, num_args = 1..=8)]
        texts: Vec<String>,
        /// Look in this repo alone (its forge name).
        #[arg(long)]
        repo: Option<String>,
        /// Look only in repos' front-page files (README.md, README, readme.md,
        /// README.markdown, CLAUDE.md, AGENTS.md at the repo root).
        #[arg(long)]
        front: bool,
        /// How many chunks (default 10, at most 50).
        #[arg(long)]
        top_k: Option<u32>,
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Search the Minds' chat rooms.
    Chat {
        #[command(subcommand)]
        command: ChatCommand,
    },
    #[command(flatten)]
    Recipe(Recipe),
    /// Admit a batch of documents, whole or not at all, and read it back.
    #[command(after_help = ADMIT_HELP)]
    Admit {
        #[arg(long, value_parser = faculty)]
        faculty: Faculty,
        /// The admitting agent's name.
        #[arg(long)]
        agent: String,
        /// The admitting session; else the environment's HUGINN_SESSION, which a Self run sets to its run.
        #[arg(long)]
        session: Option<String>,
        /// The token of the hold this exact batch got: admit it.
        #[arg(long)]
        seen: Option<String>,
        /// The documents file, or - for stdin.
        file: String,
    },
    /// The JSON Schema of a document kind or of a selection; no name lists them.
    Schema { name: Option<String> },
    /// Replay a moved campaign's history from the giver's mind into this one.
    #[command(after_help = IMPORT_HELP)]
    Import {
        /// The campaign's name: the root of its ids.
        campaign: String,
        /// The giver's instance.
        #[arg(long = "from")]
        from: String,
        /// The giver's daemon, rudp://<ip>:<port>.
        #[arg(long)]
        from_endpoint: String,
        #[arg(long, value_parser = faculty)]
        faculty: Faculty,
        /// The importing agent's name.
        #[arg(long)]
        agent: String,
        /// The importing session; else the environment's HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
    },
    /// Recall into a dispatched brief.
    Recall {
        #[command(subcommand)]
        command: RecallCommand,
    },
    /// The mind's persona document (gamecult.persona_state.v0).
    Persona {
        #[command(subcommand)]
        command: Box<PersonaCommand>,
    },
    /// Recent forge activity and open PRs in stewarded (or named) repositories.
    Activity {
        /// Repository as `Org/Repo`. Repeat for several; defaults to in-force stewardships for this instance.
        #[arg(long = "repo")]
        repos: Vec<String>,
        /// Only events after this forge feed cursor (from a previous `head`).
        #[arg(long)]
        after: Option<u64>,
    },
    /// Escalate a follow-up brief to Self (usable over the persona door).
    Escalate {
        /// The campaign's slug; the brief's source is `<campaign>:campaign:self`.
        #[arg(long)]
        campaign: String,
        /// The repository as `Org/Repo`.
        #[arg(long)]
        repo: String,
        /// What needs attention in the next Self run.
        #[arg(long)]
        item: String,
        /// Why this can wait for a Self run rather than blocking now.
        #[arg(long)]
        why_it_can_wait: String,
        /// The follow-up's label; generated from the timestamp if omitted.
        #[arg(long)]
        label: Option<String>,
        /// Target Mind slug that owns handling this escalation; defaults to EUREKA_INSTANCE.
        #[arg(long)]
        owner: Option<String>,
        /// The room alias or id where the need arose (conflicts with --dm).
        #[arg(long, conflicts_with = "dm")]
        room: Option<String>,
        /// The direct-message room id where the need arose (conflicts with --room).
        #[arg(long, conflicts_with = "room")]
        dm: Option<String>,
        /// Sender(s) heard from in --room or --dm. Repeat for several.
        #[arg(long = "heard-from")]
        heard_from: Vec<String>,
        #[arg(long, value_parser = faculty, default_value = "Member")]
        faculty: Faculty,
        /// The escalating agent's name (the daemon pins `mind-persona` on the receipt).
        #[arg(long, default_value = "mind-persona")]
        agent: String,
        /// The escalating session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
    },
    /// Queue a Self -> Face message (internal by default; pass `--room` or room/DM `--answers` for Matrix).
    NotifyFace {
        /// Matrix room alias (`#room:server`) or DM room id (`!id:server`); omit for a private Self -> Face note.
        #[arg(long)]
        room: Option<String>,
        /// Follow-up id(s) this notice answers (repeatable).
        #[arg(long = "answers")]
        answers: Vec<String>,
        /// Message body for Face (private note when internal, or what Face should tell the room/DM in her own voice).
        #[arg(long)]
        text: String,
        /// Stable notice id; generated from the timestamp if omitted.
        #[arg(long)]
        id: Option<String>,
        #[arg(long, value_parser = faculty, default_value = "SelfFaculty")]
        faculty: Faculty,
        /// The sending agent's name.
        #[arg(long, default_value = "self")]
        agent: String,
        /// The sending session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
    },
    /// List pending Self -> Face notices.
    FaceNotices {
        /// Print the pending notices as a JSON array.
        #[arg(long)]
        json: bool,
    },
    /// List open escalated briefs from Face (admitted by `mind-persona`).
    FaceInbox {
        /// Print the open inbox briefs as a JSON array.
        #[arg(long)]
        json: bool,
    },
    /// Register or update an active Self session (full door only).
    RegisterSelf {
        /// Stable session label (e.g. `huginn-dev`).
        #[arg(long)]
        label: String,
        /// Antigravity conversation id; defaults to ANTIGRAVITY_CONVERSATION_ID.
        #[arg(long = "conversation-id")]
        conversation_id: Option<String>,
        /// Matrix room alias (`#room:server`) or DM room id (`!id:server`). Repeat for several.
        #[arg(long = "room")]
        rooms: Vec<String>,
        /// Repository as `Org/Repo`. Repeat for several.
        #[arg(long = "repo")]
        repos: Vec<String>,
        /// Mark this session as the default Self session (atomically clears any previous default).
        #[arg(long = "default")]
        is_default: bool,
        #[arg(long, value_parser = faculty, default_value = "SelfFaculty")]
        faculty: Faculty,
        /// The registering agent's name.
        #[arg(long, default_value = "self")]
        agent: String,
        /// The registering session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
    },
    /// Mark a registered Self session inactive (full door only).
    UnregisterSelf {
        /// Session label to unregister.
        #[arg(long)]
        label: String,
        #[arg(long, value_parser = faculty, default_value = "SelfFaculty")]
        faculty: Faculty,
        /// The unregistering agent's name.
        #[arg(long, default_value = "self")]
        agent: String,
        /// The unregistering session; else HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
    },
    /// List active registered Self sessions (full door only).
    SelfSessions {
        /// Print the active sessions as a JSON array.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum RecallCommand {
    /// The Agent PreToolUse hook, installed as `<huginn> recall dispatch || true`: reads Claude Code's hook JSON on stdin and, when the brief cites rulings, questions or follow-ups, prints the hook JSON that appends their in-force neighbours to it. Silent when it has nothing to add; never blocks and never decides a permission, and every failure exits 0, usage errors aside.
    Dispatch {
        /// The neighbours kept per cited record.
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..))]
        top_k: u32,
        /// The cited records looked up (the first this many, in order of appearance).
        #[arg(long, default_value_t = 6, value_parser = clap::value_parser!(u32).range(1..))]
        max_anchors: u32,
        /// The characters appended at most, capped at 9000.
        #[arg(long, default_value_t = 4000, value_parser = clap::value_parser!(u32).range(1..))]
        budget: u32,
        /// The whole run's bound, from start to the last byte written.
        #[arg(long, default_value_t = 10000, value_parser = clap::value_parser!(u64).range(1..))]
        deadline_ms: u64,
    },
}

#[derive(Subcommand, Debug)]
enum PersonaCommand {
    /// The stored document with its updatedAt and receipt; `absent` (exit 1) until the first put.
    Get,
    /// Replace the persona document whole.
    Put {
        #[arg(long, value_parser = faculty)]
        faculty: Faculty,
        /// The writing agent's name.
        #[arg(long)]
        agent: String,
        /// The writing session; else the environment's HUGINN_SESSION.
        #[arg(long)]
        session: Option<String>,
        /// The stored updatedAt this put replaces; omit for the first put.
        #[arg(long)]
        expected_updated_at: Option<String>,
        /// The whole document file, or - for stdin.
        file: String,
    },
    /// Render the privacy-stripped public-Matrix session bootstrap prompt; `absent` (exit 1) until the first put.
    Seed,
    /// Add, retire/resolve/crystallize, drop, or prune anchored thoughts in thoughtMemory.
    Memory {
        #[command(subcommand)]
        command: persona::MemoryCommand,
    },
    /// Create or update a person bond in affect.socialBonds.
    Bond {
        #[command(subcommand)]
        command: persona::BondCommand,
    },
    /// Set/clear named feelings or update situationalState mood axes.
    Mood {
        #[command(subcommand)]
        command: persona::MoodCommand,
    },
    /// Add, retire, drop, or prune intentions in candidateActions.actions.
    Intention {
        #[command(subcommand)]
        command: persona::IntentionCommand,
    },
}

pub(crate) fn faculty(text: &str) -> Result<Faculty, String> {
    serde_json::from_value(Value::String(text.to_string())).map_err(|error| error.to_string())
}

/// The version, then the sha the binary was built from.
fn version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| format!("{} ({})", env!("CARGO_PKG_VERSION"), build_sha()))
}

fn build_sha() -> &'static str {
    option_env!("HUGINN_BUILD_SHA").unwrap_or("unknown")
}

/// The command line, or the exit code of having answered it (help, version) or
/// refused it (usage, as `InvalidInput`).
fn parse() -> Result<Cli, u8> {
    let mut command = Cli::command().version(version());
    for (name, text) in recipes::help() {
        command = command.mut_subcommand(name, |recipe| recipe.after_help(text));
    }
    match command.try_get_matches() {
        Ok(matches) => Cli::from_arg_matches(&matches).map_err(|error| usage(&error)),
        Err(error) => Err(usage(&error)),
    }
}

fn usage(error: &clap::Error) -> u8 {
    if error.use_stderr() {
        let text = error.to_string();
        eprintln!("InvalidInput: {}", text.trim_start_matches("error: ").trim_end());
        2
    } else {
        let _ = error.print();
        0
    }
}

fn main() -> ExitCode {
    let cli = match parse() {
        Ok(cli) => cli,
        Err(code) => return ExitCode::from(code),
    };
    match run(&Settings::from_env(), cli.command) {
        Ok(code) => ExitCode::from(code),
        Err(trouble) => {
            eprintln!("{trouble}");
            ExitCode::from(trouble.exit())
        }
    }
}

pub(crate) fn say(text: impl std::fmt::Display) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn run(settings: &Settings, command: Command) -> Result<u8, Trouble> {
    match command {
        Command::Whoami => whoami(settings),
        Command::View { id, raw } => view(settings, &id, raw),
        Command::Query { selection, near, top_k, documents } => {
            let selection = door::selection(&door::argument(&selection)?)?;
            let semantic = near.map(|text| SemanticQuery { text: Line(text), top_k: top_k.unwrap_or(DEFAULT_TOP_K) });
            query(settings, selection, semantic, None, documents)
        }
        Command::Sources {
            texts,
            repo,
            front,
            top_k,
            json,
        } => sources(settings, texts, repo, front, top_k, json),
        Command::Chat { command: ChatCommand::Search { texts, rooms, after, before, top_k, json } } => {
            chat_search(settings, texts, rooms, after.as_deref(), before.as_deref(), top_k, json)
        }
        Command::Chat { command: ChatCommand::Window { event_id, before, after, json } } => chat_window(settings, event_id, before, after, json),
        Command::Recipe(Recipe::Blocked { spec_id, page }) => {
            blocked(settings, &spec_id, page.cursor, page.documents)
        }
        Command::Recipe(recipe) => {
            let ask = recipe.ask()?;
            query(settings, door::selection_value(&ask.selection)?, ask.semantic, ask.page.cursor, ask.page.documents)
        }
        Command::Admit { faculty, agent, session, seen, file } => admit(settings, faculty, agent, session, seen, &file),
        Command::Import { campaign, from, from_endpoint, faculty, agent, session } => {
            let session = settings.session(session)?;
            import::run(settings, import::Flags { campaign, from, from_endpoint, faculty, agent, session })
        }
        Command::Persona { command } => persona::run(settings, *command),
        Command::Activity { repos, after } => activity(settings, repos, after),
        Command::Escalate {
            campaign,
            repo,
            item,
            why_it_can_wait,
            label,
            owner,
            room,
            dm,
            heard_from,
            faculty,
            agent,
            session,
        } => escalate(
            settings,
            campaign,
            repo,
            item,
            why_it_can_wait,
            label,
            owner,
            room,
            dm,
            heard_from,
            faculty,
            agent,
            session,
        ),
        Command::NotifyFace {
            room,
            answers,
            text,
            id,
            faculty,
            agent,
            session,
        } => notify_face(settings, room, answers, text, id, faculty, agent, session),
        Command::FaceNotices { json } => face_notices(settings, json),
        Command::FaceInbox { json } => face_inbox(settings, json),
        Command::RegisterSelf {
            label,
            conversation_id,
            rooms,
            repos,
            is_default,
            faculty,
            agent,
            session,
        } => register_self(settings, label, conversation_id, rooms, repos, is_default, faculty, agent, session),
        Command::UnregisterSelf {
            label,
            faculty,
            agent,
            session,
        } => unregister_self(settings, label, faculty, agent, session),
        Command::SelfSessions { json } => self_sessions(settings, json),
        Command::Recall { command: RecallCommand::Dispatch { top_k, max_anchors, budget, deadline_ms } } => Ok(recall::dispatch(
            settings,
            &recall::Flags { top_k: top_k as usize, max_anchors: max_anchors as usize, budget: budget as usize, deadline_ms },
        )),
        Command::Schema { name } => {
            let text = schema::text(name.as_deref())?;
            let _ = write!(std::io::stdout(), "{text}");
            Ok(0)
        }
    }
}

fn whoami(settings: &Settings) -> Result<u8, Trouble> {
    say(format_args!("instance {}", settings.instance.as_deref().unwrap_or("unset")));
    say(format_args!("endpoint {}", settings.endpoint.as_deref().unwrap_or("unset")));
    say(format_args!("client {}", build_sha()));
    match settings.ask(|_| HuginnMindRequest::Whoami) {
        Ok(HuginnMindResponse::Whoami(status)) => {
            say("reachable yes");
            say(format_args!(
                "documents {} receipts {} index {} epoch {}",
                status.documents,
                status.receipts,
                render::index_state(&status.index),
                status.schema_epoch
            ));
            say(format_args!("persona {}", render::persona_state(&status.persona)));
            Ok(0)
        }
        Ok(other) => {
            say("reachable no");
            Err(unexpected(&other))
        }
        Err(trouble) => {
            say("reachable no");
            Err(trouble)
        }
    }
}

fn view(settings: &Settings, id: &str, raw: bool) -> Result<u8, Trouble> {
    let reference = PipelineRef { kind: door::kind_of(id)?, id: Short(id.to_string()) };
    match settings.ask(|instance| HuginnMindRequest::View { instance: instance.clone(), id: reference })? {
        HuginnMindResponse::View(Some(found)) => {
            say(render::view(&found, raw));
            Ok(0)
        }
        HuginnMindResponse::View(None) => {
            say(format_args!("absent {id}"));
            Ok(1)
        }
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

fn query(
    settings: &Settings,
    mut selection: Selection,
    semantic: Option<SemanticQuery>,
    cursor: Option<String>,
    documents: bool,
) -> Result<u8, Trouble> {
    if documents {
        selection.projection = PROJECTION_DOCUMENT.to_string();
    }
    if cursor.is_some() {
        selection.cursor = cursor;
    }
    selection.limit.get_or_insert(DEFAULT_LIMIT);
    match settings.ask(|instance| HuginnMindRequest::Query { instance: instance.clone(), selection, semantic })? {
        HuginnMindResponse::Query(page) => {
            show(&page);
            Ok(0)
        }
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

/// The open questions that hold a spec, and the answered-`retire` ones whose
/// claims are not yet resolved: `eureka_state::hold`'s answer, the one the
/// heartbeat's gate reads, printed as a selection of those questions.
fn blocked(
    settings: &Settings,
    spec_id: &str,
    cursor: Option<String>,
    documents: bool,
) -> Result<u8, Trouble> {
    let spec = PipelineRef {
        kind: door::kind_of(spec_id)?,
        id: Short(spec_id.to_string()),
    };
    let failure: RefCell<Option<Trouble>> = RefCell::new(None);
    let as_of = Cell::new(0);
    let ask = |selection: &Selection| -> anyhow::Result<PipelineSelectionPage> {
        let selection = selection.clone();
        match settings.ask(|instance| HuginnMindRequest::Query {
            instance: instance.clone(),
            selection,
            semantic: None,
        }) {
            Ok(HuginnMindResponse::Query(page)) => {
                as_of.set(page.as_of);
                Ok(page)
            }
            Ok(_) => Err(anyhow::anyhow!(
                "the mind answered a query with something else"
            )),
            Err(trouble) => {
                *failure.borrow_mut() = Some(trouble);
                Err(anyhow::anyhow!("the mind could not be asked"))
            }
        }
    };
    let holding = match hold::holds(&ask) {
        Ok(holds) => holds,
        Err(error) => {
            return Err(failure
                .take()
                .unwrap_or_else(|| Trouble::Internal(error.to_string())));
        }
    };
    let keys: Vec<String> = holding
        .iter()
        .filter(|held| held.items.contains(&spec))
        .map(|held| held.question.id.id.0.clone())
        .collect();
    if keys.is_empty() {
        say(format_args!("matched 0 as_of {} next -", as_of.get()));
        return Ok(0);
    }
    let selection = Selection {
        keys: Some(keys),
        ..Selection::default()
    };
    query(settings, selection, None, cursor, documents)
}

fn sources(
    settings: &Settings,
    texts: Vec<String>,
    repo: Option<String>,
    front: bool,
    top_k: Option<u32>,
    json: bool,
) -> Result<u8, Trouble> {
    let query = SourceQuery {
        text: Line::default(),
        texts: texts.into_iter().map(Line).collect(),
        top_k: top_k.unwrap_or(DEFAULT_TOP_K),
        repo: repo.map(Short),
        front,
    };
    match settings.ask(|instance| HuginnMindRequest::SearchSources {
        instance: instance.clone(),
        query,
    })? {
        HuginnMindResponse::Sources(found) => {
            if json {
                say(serde_json::to_string_pretty(&found).map_err(|error| Trouble::Internal(error.to_string()))?);
            } else {
                say(render::source_hits(&found));
            }
            Ok(0)
        }
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

fn chat_search(
    settings: &Settings,
    texts: Vec<String>,
    rooms: Vec<String>,
    after: Option<&str>,
    before: Option<&str>,
    top_k: Option<u32>,
    json: bool,
) -> Result<u8, Trouble> {
    let now = chrono::Utc::now();
    let one_room = rooms.len() == 1;
    let query = ChatQuery {
        texts: texts.into_iter().map(Line).collect(),
        rooms: rooms.into_iter().map(Short).collect(),
        after_ms: after.map(|text| chat::instant_ms("--after", text, now)).transpose()?,
        before_ms: before.map(|text| chat::instant_ms("--before", text, now)).transpose()?,
        top_k: top_k.unwrap_or(DEFAULT_TOP_K),
    };
    match settings.ask(|instance| HuginnMindRequest::SearchChat { instance: instance.clone(), query })? {
        HuginnMindResponse::Chat(found) => {
            if json {
                say(serde_json::to_string_pretty(&found).map_err(|error| Trouble::Internal(error.to_string()))?);
            } else {
                say(render::chat_hits(&found, one_room));
            }
            Ok(0)
        }
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

fn chat_window(settings: &Settings, event_id: String, before: Option<u32>, after: Option<u32>, json: bool) -> Result<u8, Trouble> {
    let query = ChatWindowQuery { event_id: Short(event_id), before: before.unwrap_or(DEFAULT_WINDOW), after: after.unwrap_or(DEFAULT_WINDOW) };
    match settings.ask(|instance| HuginnMindRequest::ChatWindow { instance: instance.clone(), query })? {
        HuginnMindResponse::ChatWindow(found) => {
            if json {
                say(serde_json::to_string_pretty(&found).map_err(|error| Trouble::Internal(error.to_string()))?);
            } else {
                say(render::chat_window(&found));
            }
            Ok(0)
        }
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

fn show(page: &PipelineSelectionPage) {
    match &page.items {
        PipelinePageItems::Headers(headers) => {
            for header in headers {
                say(render::header(header));
            }
        }
        PipelinePageItems::Documents(views) => {
            for (index, found) in views.iter().enumerate() {
                if index > 0 {
                    say("");
                }
                say(render::view(found, false));
            }
        }
    }
    say(format_args!("matched {} as_of {} next {}", page.matched, page.as_of, page.next.as_deref().unwrap_or("-")));
}

fn admit(
    settings: &Settings,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
    seen: Option<String>,
    file: &str,
) -> Result<u8, Trouble> {
    let session = settings.session(session)?;
    let documents = door::documents(&door::file_or_stdin(file)?)?;
    if documents.is_empty() || documents.len() > BATCH_MAX {
        return Err(Trouble::invalid(format!("a batch is 1 to {BATCH_MAX} documents, this one has {}", documents.len())));
    }
    let token = admit_hold::token(&documents, &agent);
    match seen {
        Some(seen) if seen != token => {
            return Err(Trouble::invalid("--seen is not the token of this batch and agent; run without it to get one"));
        }
        Some(_) => {}
        None => {
            let deadline = Instant::now() + HOLD_CHECK;
            let call = |selection, semantic| {
                settings.ask_until(deadline, |instance| HuginnMindRequest::Query { instance: instance.clone(), selection, semantic: Some(semantic) })
            };
            match admit_hold::check(call, &documents, &token) {
                Ok(Some(held)) => {
                    say(held.trim_end());
                    return Ok(6);
                }
                Ok(None) => {}
                Err(trouble) => eprintln!("near-neighbour check did not run ({}); this admit was not held", trouble.code()),
            }
        }
    }
    let sent = documents.clone();
    let provenance = PipelineProvenance { faculty, agent: Short(agent), session: Short(session), tool: Short(TOOL.to_string()), imported_from: None };
    let request = |instance: &Slug| {
        HuginnMindRequest::Admit(PipelineAdmissionBatch { instance: instance.clone(), provenance, documents })
    };
    let response = settings.ask(request)?;
    handle_admit_outcome(settings, response, &sent)
}

fn handle_admit_outcome(settings: &Settings, response: HuginnMindResponse, sent: &[PipelineDocument]) -> Result<u8, Trouble> {
    match response {
        HuginnMindResponse::Admit(PipelineAdmissionOutcome::Committed { receipt_id, committed_at, writes }) => {
            say(format_args!("Committed {receipt_id} at {committed_at}"));
            for write in &writes {
                say(format_args!("wrote {}", write.id.0));
            }
            read_back(settings, sent)
        }
        HuginnMindResponse::Admit(PipelineAdmissionOutcome::AlreadyAdmitted { receipt_id }) => {
            say(format_args!("AlreadyAdmitted {receipt_id}"));
            read_back(settings, sent)
        }
        HuginnMindResponse::Admit(PipelineAdmissionOutcome::Refused(refusal)) | HuginnMindResponse::Refused(refusal) => {
            Ok(refused(&refusal))
        }
        HuginnMindResponse::Admit(PipelineAdmissionOutcome::Conflict { identities }) => {
            say("Conflict");
            for identity in &identities {
                say(format_args!("conflicts {}", identity.id.0));
            }
            Ok(1)
        }
        other => Err(unexpected(&other)),
    }
}

fn stewarded_repos(settings: &Settings) -> Result<Vec<OrgRepo>, Trouble> {
    let owner = settings.client()?.instance().0.clone();
    let mut selection = door::selection_value(&serde_json::json!({
        "schemas": [PipelineKind::Stewardship.type_id()],
        "fields": [{ "index": "in_force", "op": "any_of", "values": ["true"] }],
        "limit": DEFAULT_LIMIT,
    }))?;
    let mut repos: Vec<OrgRepo> = Vec::new();
    loop {
        let page = match settings.ask(|instance| HuginnMindRequest::Query {
            instance: instance.clone(),
            selection: selection.clone(),
            semantic: None,
        })? {
            HuginnMindResponse::Query(page) => page,
            HuginnMindResponse::Refused(refusal) => {
                return Err(Trouble::Internal(format!("stewardship query refused: {refusal:?}")));
            }
            other => return Err(unexpected(&other)),
        };
        let PipelinePageItems::Headers(headers) = page.items else {
            return Err(Trouble::Internal("stewardship query answered documents, not headers".into()));
        };
        for header in headers {
            if let PipelineFacts::Stewardship { instance, repo, .. } = header.facts
                && instance.0 == owner
                && !repos.iter().any(|held| held.0.eq_ignore_ascii_case(&repo.0))
            {
                repos.push(repo);
                if repos.len() >= ACTIVITY_REPOS_MAX {
                    return Ok(repos);
                }
            }
        }
        let Some(next) = page.next else {
            return Ok(repos);
        };
        selection.cursor = Some(next);
    }
}

fn activity(settings: &Settings, repos: Vec<String>, after: Option<u64>) -> Result<u8, Trouble> {
    let repos = if repos.is_empty() {
        stewarded_repos(settings)?
    } else {
        if repos.len() > ACTIVITY_REPOS_MAX {
            return Err(Trouble::invalid(format!(
                "at most {ACTIVITY_REPOS_MAX} repositories may be queried at once"
            )));
        }
        let mut parsed = Vec::with_capacity(repos.len());
        for raw in repos {
            let repo = OrgRepo(raw);
            repo.validate_org_repo()
                .map_err(|refusal| Trouble::invalid(format!("--repo is not Org/Repo: {refusal:?}")))?;
            if !parsed.iter().any(|held: &OrgRepo| held.0.eq_ignore_ascii_case(&repo.0)) {
                parsed.push(repo);
            }
        }
        parsed
    };
    match settings.ask(|instance| HuginnMindRequest::StewardedActivity {
        instance: instance.clone(),
        repos,
        after,
    })? {
        HuginnMindResponse::Activity(found) => {
            say(render::activity(&found));
            Ok(0)
        }
        HuginnMindResponse::Refused(MindRefusal::Unavailable { detail }) => Err(Trouble::Unavailable(detail)),
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

#[allow(clippy::too_many_arguments)]
fn escalate(
    settings: &Settings,
    campaign: String,
    repo: String,
    item: String,
    why_it_can_wait: String,
    label: Option<String>,
    owner: Option<String>,
    room: Option<String>,
    dm: Option<String>,
    heard_from: Vec<String>,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
) -> Result<u8, Trouble> {
    let session = settings.session(session)?;
    if !heard_from.is_empty() && room.is_none() && dm.is_none() {
        return Err(Trouble::invalid("--heard-from requires --room or --dm"));
    }
    if item.trim().is_empty() {
        return Err(Trouble::invalid("--item must not be blank"));
    }
    if why_it_can_wait.trim().is_empty() {
        return Err(Trouble::invalid("--why-it-can-wait must not be blank"));
    }
    let owner = match owner {
        Some(raw) => {
            let slug = Slug(raw);
            slug.validate_slug().map_err(|refusal| {
                Trouble::invalid(format!("--owner is not a valid Mind slug: {refusal:?}"))
            })?;
            Some(slug)
        }
        None => None,
    };
    let expected_owner = match &owner {
        Some(slug) => slug.0.clone(),
        None => settings.client()?.instance().0.clone(),
    };
    let campaign = Slug(campaign);
    let label = Label(label.unwrap_or_else(|| default_id("esc")));
    let repo = OrgRepo(repo);
    let item = Line(item);
    let why_it_can_wait = Line(why_it_can_wait);
    let origin = match (room, dm) {
        (Some(rooms), None) => Some(MemoryOrigin::Room {
            rooms: Short(rooms),
            heard_from: heard_from.into_iter().map(Short).collect(),
        }),
        (None, Some(room)) => Some(MemoryOrigin::Direct {
            room: Short(room),
            with: heard_from.into_iter().map(Short).collect(),
        }),
        (None, None) => None,
        (Some(_), Some(_)) => return Err(Trouble::invalid("--room and --dm cannot both be given")),
    };
    let expected = PipelineDocument::FollowUp(PipelineFollowUp {
        campaign: campaign.clone(),
        label: label.clone(),
        source: PipelineRef {
            kind: PipelineKind::Campaign,
            id: Short(format!("{}:campaign:self", campaign.0)),
        },
        repo: repo.clone(),
        locations: Vec::new(),
        item: item.clone(),
        why_it_can_wait: why_it_can_wait.clone(),
        owner: Short(expected_owner),
        origin: origin.clone(),
    });
    expected
        .validate()
        .map_err(|refusal| Trouble::invalid(format!("invalid escalation field: {refusal:?}")))?;
    let provenance = PipelineProvenance {
        faculty,
        agent: Short(agent),
        session: Short(session),
        tool: Short(TOOL.to_string()),
        imported_from: None,
    };
    let response = settings.ask(|instance| HuginnMindRequest::EscalateGoal {
        instance: instance.clone(),
        provenance,
        campaign,
        label,
        repo,
        item,
        why_it_can_wait,
        origin,
        owner,
    })?;
    handle_admit_outcome(settings, response, &[expected])
}

#[allow(clippy::too_many_arguments)]
fn notify_face(
    settings: &Settings,
    room: Option<String>,
    answers: Vec<String>,
    text: String,
    id: Option<String>,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
) -> Result<u8, Trouble> {
    let session = settings.session(session)?;
    if text.trim().is_empty() {
        return Err(Trouble::invalid("--text must not be blank"));
    }
    if text.len() > FACE_NOTICE_TEXT_MAX {
        return Err(Trouble::invalid(format!(
            "--text exceeds {FACE_NOTICE_TEXT_MAX} bytes"
        )));
    }
    if let Some(ref r) = room
        && r.trim().is_empty()
    {
        return Err(Trouble::invalid("--room must not be blank"));
    }
    if answers.len() > FACE_NOTICE_ANSWERS_MAX {
        return Err(Trouble::invalid(format!(
            "at most {FACE_NOTICE_ANSWERS_MAX} --answers may be given"
        )));
    }
    let mut parsed_answers = Vec::with_capacity(answers.len());
    for raw in answers {
        let kind = door::kind_of(&raw)?;
        if kind != PipelineKind::FollowUp {
            return Err(Trouble::invalid(format!(
                "--answers must name a follow_up id, not {}",
                kind.name()
            )));
        }
        let pref = PipelineRef { kind, id: Short(raw) };
        pref.validate_ref()
            .map_err(|refusal| Trouble::invalid(format!("invalid --answers id: {refusal:?}")))?;
        parsed_answers.push(pref);
    }
    let id = Label(id.unwrap_or_else(|| default_id("fn")));
    id.validate_label()
        .map_err(|refusal| Trouble::invalid(format!("invalid --id: {refusal:?}")))?;
    let provenance = PipelineProvenance {
        faculty,
        agent: Short(agent),
        session: Short(session),
        tool: Short(TOOL.to_string()),
        imported_from: None,
    };
    let room = room.map(Short);
    let text = Para(text);
    match settings.ask(|instance| HuginnMindRequest::NotifyFace {
        instance: instance.clone(),
        provenance,
        id,
        room,
        answers: parsed_answers,
        text,
    })? {
        HuginnMindResponse::NotifyFace(NotifyFaceOutcome::Queued { id, target, receipt_id }) => {
            match target {
                FaceNoticeTarget::Room { room, .. } => {
                    say(format_args!("Queued {} room={} receipt={receipt_id}", id.0, room.0));
                }
                FaceNoticeTarget::Direct { room, .. } => {
                    say(format_args!("Queued {} dm={} receipt={receipt_id}", id.0, room.0));
                }
                FaceNoticeTarget::Internal => {
                    say(format_args!("Queued {} internal receipt={receipt_id}", id.0));
                }
            }
            Ok(0)
        }
        HuginnMindResponse::NotifyFace(NotifyFaceOutcome::AlreadyQueued { id, target, status }) => {
            let dest = target.room().unwrap_or("internal");
            say(format_args!("AlreadyQueued {} {dest} {status:?}", id.0));
            Ok(0)
        }
        HuginnMindResponse::NotifyFace(NotifyFaceOutcome::Refused(refusal))
        | HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

fn face_notices(settings: &Settings, json: bool) -> Result<u8, Trouble> {
    match settings.ask(|instance| HuginnMindRequest::PendingFaceNotices {
        instance: instance.clone(),
    })? {
        HuginnMindResponse::FaceNotices(notices) => {
            if json {
                say(serde_json::to_string_pretty(&notices).map_err(|error| Trouble::Internal(error.to_string()))?);
                return Ok(0);
            }
            if notices.is_empty() {
                say("none");
                return Ok(0);
            }
            for notice in notices {
                let dest = match &notice.target {
                    FaceNoticeTarget::Room { room, .. } => format!("room={}", room.0),
                    FaceNoticeTarget::Direct { room, .. } => format!("dm={}", room.0),
                    FaceNoticeTarget::Internal => "internal".to_string(),
                };
                let mut header = format!(
                    "{} {dest} at={} from={}/{}",
                    notice.id.0,
                    notice.created_at,
                    notice.sender_agent.0,
                    notice.sender_session.0
                );
                if !notice.answers.is_empty() {
                    let refs: Vec<&str> = notice.answers.iter().map(|r| r.id.0.as_str()).collect();
                    header.push_str(&format!(" answers={}", refs.join(",")));
                }
                say(header);
                for line in notice.text.0.lines() {
                    say(format_args!("  {line}"));
                }
            }
            Ok(0)
        }
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

#[derive(Serialize)]
struct FaceInboxItem {
    id: String,
    campaign: String,
    label: String,
    repo: String,
    owner: String,
    item: String,
    why_it_can_wait: String,
    origin: Option<MemoryOrigin>,
    admitted_at: String,
    ordinal: u64,
    receipt_id: String,
}

fn face_inbox(settings: &Settings, json: bool) -> Result<u8, Trouble> {
    let mut selection = door::selection_value(&serde_json::json!({
        "schemas": [PipelineKind::FollowUp.type_id()],
        "fields": [{ "index": "in_force", "op": "any_of", "values": ["true"] }],
        "projection": PROJECTION_DOCUMENT,
        "limit": DEFAULT_LIMIT,
    }))?;
    let mut entries: Vec<FaceInboxItem> = Vec::new();
    loop {
        let page = match settings.ask(|instance| HuginnMindRequest::Query {
            instance: instance.clone(),
            selection: selection.clone(),
            semantic: None,
        })? {
            HuginnMindResponse::Query(page) => page,
            HuginnMindResponse::Refused(refusal) => return Ok(refused(&refusal)),
            other => return Err(unexpected(&other)),
        };
        let PipelinePageItems::Documents(views) = page.items else {
            return Err(Trouble::Internal("face-inbox query answered headers, not documents".into()));
        };
        for view in views {
            if !matches!(view.status, PipelineStatus::InForce) {
                continue;
            }
            let PipelineDocument::FollowUp(fu) = view.document else {
                continue;
            };
            if view.admission.provenance.agent.0 != "mind-persona" {
                continue;
            }
            entries.push(FaceInboxItem {
                id: view.id.id.0,
                campaign: fu.campaign.0,
                label: fu.label.0,
                repo: fu.repo.0,
                owner: fu.owner.0,
                item: fu.item.0,
                why_it_can_wait: fu.why_it_can_wait.0,
                origin: fu.origin,
                admitted_at: view.admission.admitted_at,
                ordinal: view.admission.ordinal,
                receipt_id: view.admission.receipt_id,
            });
        }
        let Some(next) = page.next else {
            break;
        };
        selection.cursor = Some(next);
    }
    entries.sort_by_key(|entry| entry.ordinal);
    if json {
        say(serde_json::to_string_pretty(&entries).map_err(|error| Trouble::Internal(error.to_string()))?);
        return Ok(0);
    }
    if entries.is_empty() {
        say("none");
        return Ok(0);
    }
    for entry in entries {
        let origin = match &entry.origin {
            Some(MemoryOrigin::Room { rooms, .. }) => format!(" room={}", rooms.0),
            Some(MemoryOrigin::Direct { room, .. }) => format!(" dm={}", room.0),
            Some(MemoryOrigin::Wake) => " origin=wake".into(),
            Some(MemoryOrigin::SelfRun { run }) => format!(" origin=self_run({})", run.0),
            Some(MemoryOrigin::Sleep { run }) => format!(" origin=sleep({})", run.0),
            None => String::new(),
        };
        say(format_args!(
            "{} owner={} repo={} at={} ordinal={}{origin}",
            entry.id, entry.owner, entry.repo, entry.admitted_at, entry.ordinal
        ));
        say(format_args!("  {}", entry.item));
        say(format_args!("  why: {}", entry.why_it_can_wait));
    }
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn register_self(
    settings: &Settings,
    label: String,
    conversation_id: Option<String>,
    rooms: Vec<String>,
    repos: Vec<String>,
    is_default: bool,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
) -> Result<u8, Trouble> {
    let session = settings.session(session)?;
    let label = Label(label);
    label
        .validate_label()
        .map_err(|refusal| Trouble::invalid(format!("invalid --label: {refusal:?}")))?;
    let conversation_id = match conversation_id {
        Some(value) => value,
        None => match std::env::var("ANTIGRAVITY_CONVERSATION_ID") {
            Ok(value) if !value.trim().is_empty() => value,
            Ok(_) | Err(std::env::VarError::NotPresent) => {
                return Err(Trouble::invalid(
                    "--conversation-id is required (or set ANTIGRAVITY_CONVERSATION_ID)",
                ));
            }
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(Trouble::invalid("ANTIGRAVITY_CONVERSATION_ID is not valid UTF-8"));
            }
        },
    };
    validate_conversation_id(&conversation_id)
        .map_err(|refusal| Trouble::invalid(format!("invalid --conversation-id: {refusal:?}")))?;
    if rooms.len() > SELF_SESSION_ROOMS_MAX {
        return Err(Trouble::invalid(format!(
            "at most {SELF_SESSION_ROOMS_MAX} --room values may be given"
        )));
    }
    let mut parsed_rooms = Vec::with_capacity(rooms.len());
    for raw in rooms {
        validate_room_target(&raw)
            .map_err(|refusal| Trouble::invalid(format!("invalid --room: {refusal:?}")))?;
        let room = Short(raw);
        if !parsed_rooms.contains(&room) {
            parsed_rooms.push(room);
        }
    }
    if repos.len() > SELF_SESSION_REPOS_MAX {
        return Err(Trouble::invalid(format!(
            "at most {SELF_SESSION_REPOS_MAX} --repo values may be given"
        )));
    }
    let mut parsed_repos = Vec::with_capacity(repos.len());
    for raw in repos {
        let repo = OrgRepo(raw);
        repo.validate_org_repo()
            .map_err(|refusal| Trouble::invalid(format!("--repo is not Org/Repo: {refusal:?}")))?;
        if !parsed_repos.contains(&repo) {
            parsed_repos.push(repo);
        }
    }
    let provenance = PipelineProvenance {
        faculty,
        agent: Short(agent),
        session: Short(session),
        tool: Short(TOOL.to_string()),
        imported_from: None,
    };
    match settings.ask(|instance| HuginnMindRequest::RegisterSelf {
        instance: instance.clone(),
        provenance,
        label,
        conversation_id: Short(conversation_id),
        rooms: parsed_rooms,
        repos: parsed_repos,
        is_default,
    })? {
        HuginnMindResponse::RegisterSelf(RegisterSelfOutcome::Registered {
            session,
            cleared_default,
            receipt_id,
        }) => {
            let default_str = if session.is_default { "yes" } else { "no" };
            let cleared = cleared_default
                .as_ref()
                .map(|old| format!(" cleared_default={}", old.0))
                .unwrap_or_default();
            say(format_args!(
                "Registered {} conversation={} default={default_str}{cleared} receipt={receipt_id}",
                session.label.0, session.conversation_id.0
            ));
            Ok(0)
        }
        HuginnMindResponse::RegisterSelf(RegisterSelfOutcome::Refused(refusal))
        | HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

fn unregister_self(
    settings: &Settings,
    label: String,
    faculty: Faculty,
    agent: String,
    session: Option<String>,
) -> Result<u8, Trouble> {
    let session = settings.session(session)?;
    let label = Label(label);
    label
        .validate_label()
        .map_err(|refusal| Trouble::invalid(format!("invalid --label: {refusal:?}")))?;
    let provenance = PipelineProvenance {
        faculty,
        agent: Short(agent),
        session: Short(session),
        tool: Short(TOOL.to_string()),
        imported_from: None,
    };
    match settings.ask(|instance| HuginnMindRequest::UnregisterSelf {
        instance: instance.clone(),
        provenance,
        label,
    })? {
        HuginnMindResponse::UnregisterSelf(UnregisterSelfOutcome::Unregistered { label, receipt_id }) => {
            say(format_args!("Unregistered {} receipt={receipt_id}", label.0));
            Ok(0)
        }
        HuginnMindResponse::UnregisterSelf(UnregisterSelfOutcome::AlreadyInactive { label }) => {
            say(format_args!("AlreadyInactive {}", label.0));
            Ok(0)
        }
        HuginnMindResponse::UnregisterSelf(UnregisterSelfOutcome::Refused(refusal))
        | HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

fn format_self_session_line(
    label: &str,
    conversation_id: Option<&str>,
    is_default: bool,
    updated_at: &str,
    rooms: &[Short],
    repos: &[OrgRepo],
) -> String {
    let default_str = if is_default { "yes" } else { "no" };
    let mut line = match conversation_id {
        Some(cid) => format!("{label} conversation={cid} default={default_str} updated={updated_at}"),
        None => format!("{label} default={default_str} updated={updated_at}"),
    };
    if !rooms.is_empty() {
        let rooms: Vec<&str> = rooms.iter().map(|r| r.0.as_str()).collect();
        line.push_str(&format!(" rooms={}", rooms.join(",")));
    }
    if !repos.is_empty() {
        let repos: Vec<&str> = repos.iter().map(|r| r.0.as_str()).collect();
        line.push_str(&format!(" repos={}", repos.join(",")));
    }
    line
}

fn render_self_sessions<T: Serialize>(
    items: &[T],
    json: bool,
    render_line: impl Fn(&T) -> String,
) -> Result<u8, Trouble> {
    if json {
        say(serde_json::to_string_pretty(items).map_err(|error| Trouble::Internal(error.to_string()))?);
        return Ok(0);
    }
    if items.is_empty() {
        say("none");
        return Ok(0);
    }
    for item in items {
        say(render_line(item));
    }
    Ok(0)
}

fn self_sessions(settings: &Settings, json: bool) -> Result<u8, Trouble> {
    match settings.ask(|instance| HuginnMindRequest::ListSelfSessions {
        instance: instance.clone(),
    })? {
        HuginnMindResponse::SelfSessions(sessions) => render_self_sessions(&sessions, json, |s| {
            format_self_session_line(
                &s.label.0,
                Some(&s.conversation_id.0),
                s.is_default,
                &s.updated_at,
                &s.rooms,
                &s.repos,
            )
        }),
        HuginnMindResponse::SelfSessionSummaries(summaries) => {
            render_self_sessions(&summaries, json, |s| {
                format_self_session_line(&s.label.0, None, s.is_default, &s.updated_at, &s.rooms, &s.repos)
            })
        }
        HuginnMindResponse::Refused(refusal) => Ok(refused(&refusal)),
        other => Err(unexpected(&other)),
    }
}

/// The end-to-end check that the mind kept what was sent: one `keys` query,
/// each stored document compared with the one sent. A difference is exit 5,
/// not silence, whatever dropped it (an older leaf, a serde default, skew).
fn read_back(settings: &Settings, sent: &[PipelineDocument]) -> Result<u8, Trouble> {
    let keys = sent
        .iter()
        .map(|document| pipeline_key(document).map_err(|refusal| Trouble::Internal(format!("a committed document has no key: {refusal:?}"))))
        .collect::<Result<Vec<_>, _>>()?;
    let selection = Selection {
        keys: Some(keys.clone()),
        projection: PROJECTION_DOCUMENT.to_string(),
        limit: Some(u32::try_from(keys.len()).unwrap_or(u32::MAX)),
        ..Selection::default()
    };
    let page = match settings.ask(|instance| HuginnMindRequest::Query { instance: instance.clone(), selection, semantic: None })? {
        HuginnMindResponse::Query(page) => page,
        HuginnMindResponse::Refused(refusal) => return Ok(refused(&refusal)),
        other => return Err(unexpected(&other)),
    };
    let PipelinePageItems::Documents(stored) = page.items else {
        return Err(Trouble::Internal("the read-back answered headers, not documents".to_string()));
    };
    let mut differing = Vec::new();
    for (key, document) in keys.iter().zip(sent) {
        let held = stored.iter().find(|found| &found.id.id.0 == key);
        match held {
            None => differing.push(format!("{key}: missing from the read-back")),
            Some(found) if found.document == *document => {}
            Some(found) => {
                let (mut paths, sent_value, held_value) = (Vec::new(), to_value(document), to_value(&found.document));
                differences(&sent_value, &held_value, "", &mut paths);
                let shown = if paths.is_empty() { "the document".to_string() } else { paths.join(", ") };
                differing.push(format!("{key}: {shown}"));
            }
        }
    }
    if differing.is_empty() {
        say(format_args!("read back {} equal", sent.len()));
        Ok(0)
    } else {
        Err(Trouble::ReadBackDiffers(format!(
            "{}; the batch is committed, so supersede the documents that differ",
            differing.join("; ")
        )))
    }
}

fn to_value(document: &PipelineDocument) -> Value {
    serde_json::to_value(document).unwrap_or(Value::Null)
}

/// The field paths at which two documents differ, including a field only one
/// of them carries.
fn differences(sent: &Value, held: &Value, path: &str, out: &mut Vec<String>) {
    match (sent, held) {
        (Value::Object(sent), Value::Object(held)) => {
            for key in sent.keys().chain(held.keys().filter(|key| !sent.contains_key(*key))) {
                let here = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                match (sent.get(key), held.get(key)) {
                    (Some(sent), Some(held)) => differences(sent, held, &here, out),
                    _ => out.push(here),
                }
            }
        }
        (Value::Array(sent), Value::Array(held)) if sent.len() == held.len() => {
            for (index, (sent, held)) in sent.iter().zip(held).enumerate() {
                differences(sent, held, &format!("{path}[{index}]"), out);
            }
        }
        _ if sent == held => {}
        _ => out.push(path.to_string()),
    }
}

/// A refusal is the mind's answer: stdout, exit 1.
pub(crate) fn refused(refusal: &MindRefusal) -> u8 {
    say(format_args!("Refused {refusal:?}"));
    1
}

pub(crate) fn unexpected(answer: &HuginnMindResponse) -> Trouble {
    let name = match answer {
        HuginnMindResponse::Whoami(_) => "whoami",
        HuginnMindResponse::Admit(_) => "admit",
        HuginnMindResponse::View(_) => "view",
        HuginnMindResponse::Query(_) => "query",
        HuginnMindResponse::Persona(_) => "a persona",
        HuginnMindResponse::PersonaPut(_) => "a persona put",
        HuginnMindResponse::Sources(_) => "source hits",
        HuginnMindResponse::Chat(_) => "chat hits",
        HuginnMindResponse::ChatWindow(_) => "a chat window",
        HuginnMindResponse::Activity(_) => "repo activity",
        HuginnMindResponse::RootsTouched(_) => "roots touched",
        HuginnMindResponse::NotifyFace(_) => "notify face",
        HuginnMindResponse::FaceNotices(_) => "face notices",
        HuginnMindResponse::AckFaceNotices(_) => "ack face notices",
        HuginnMindResponse::RegisterSelf(_) => "register self",
        HuginnMindResponse::UnregisterSelf(_) => "unregister self",
        HuginnMindResponse::SelfSessions(_) => "self sessions",
        HuginnMindResponse::SelfSessionSummaries(_) => "self session summaries",
        HuginnMindResponse::Refused(_) => "a refusal",
        HuginnMindResponse::Deferred(_) => "a deferral",
    };
    Trouble::Internal(format!("the daemon answered with {name}, which this call did not ask for"))
}

/// Generates a collision-resistant default `Label` carrying a wall-clock
/// timestamp, PID, and 64-bit random hex nonce so multi-host, PID-reuse, and
/// clock-rollback calls do not collide. Always fits within `Label`'s 64-byte bound.
fn default_id(prefix: &str) -> String {
    default_id_at(prefix, chrono::Utc::now().timestamp_millis(), std::process::id())
}

fn default_id_at(prefix: &str, timestamp_ms: i64, pid: u32) -> String {
    let nonce = random_nonce_u64();
    format!("{prefix}-{timestamp_ms}-{pid}-{nonce:016x}")
}

fn random_nonce_u64() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = Sha256::new();
    #[cfg(unix)]
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        let mut os_bytes = [0_u8; 16];
        if std::io::Read::read_exact(&mut file, &mut os_bytes).is_ok() {
            hasher.update(os_bytes);
        }
    }
    // Mix OS-seeded stdlib RandomState entropy, monotonic counter, PID, and
    // nanosecond SystemTime so every call is unique across hosts, PIDs, and
    // same-millisecond bursts even without /dev/urandom.
    let mut s1 = RandomState::new().build_hasher();
    s1.write_u64(seq);
    let mut s2 = RandomState::new().build_hasher();
    s2.write_u32(std::process::id());
    hasher.update(s1.finish().to_le_bytes());
    hasher.update(s2.finish().to_le_bytes());
    hasher.update(seq.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    hasher.update(nanos.to_le_bytes());
    let digest = hasher.finalize();
    u64::from_le_bytes(digest[..8].try_into().expect("SHA-256 is 32 bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ids_are_distinct_valid_labels_with_hex_nonce() {
        use std::collections::BTreeSet;
        let mut seen = BTreeSet::new();
        for prefix in ["esc", "fn"] {
            for _ in 0..64 {
                // Pin identical timestamp and PID to prove randomness prevents collisions.
                let id = default_id_at(prefix, 1_800_000_000_000, 4242);
                assert!(id.starts_with(&format!("{prefix}-1800000000000-4242-")), "{id}");
                let suffix = id.rsplit('-').next().unwrap();
                assert_eq!(suffix.len(), 16, "64-bit hex nonce: {id}");
                assert!(suffix.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')), "{id}");
                Label(id.clone()).validate_label().unwrap_or_else(|e| panic!("invalid label {id}: {e:?}"));
                assert!(seen.insert(id), "collision detected");
            }
        }
    }

    #[test]
    fn cli_parses_persona_intention_retire_drop_and_prune() {
        let retire = Cli::try_parse_from([
            "huginn", "persona", "intention", "retire", "--faculty", "Hands", "--agent", "a", "--session", "s", "i-1",
        ])
        .unwrap();
        let Command::Persona { command: retire_cmd } = retire.command else {
            panic!("expected Command::Persona");
        };
        assert!(matches!(
            *retire_cmd,
            PersonaCommand::Intention {
                command: persona::IntentionCommand::Retire { ref id, .. }
            } if id == "i-1"
        ));

        let drop = Cli::try_parse_from([
            "huginn", "persona", "intention", "drop", "--faculty", "Hands", "--agent", "a", "i-1", "i-2",
        ])
        .unwrap();
        let Command::Persona { command: drop_cmd } = drop.command else {
            panic!("expected Command::Persona");
        };
        assert!(matches!(
            *drop_cmd,
            PersonaCommand::Intention {
                command: persona::IntentionCommand::Drop { ref ids, .. }
            } if ids == &["i-1", "i-2"]
        ));

        assert!(Cli::try_parse_from([
            "huginn", "persona", "intention", "drop", "--faculty", "Hands", "--agent", "a",
        ])
        .is_err());

        let prune = Cli::try_parse_from([
            "huginn", "persona", "intention", "prune", "--faculty", "Hands", "--agent", "a",
        ])
        .unwrap();
        let Command::Persona { command: prune_cmd } = prune.command else {
            panic!("expected Command::Persona");
        };
        assert!(matches!(
            *prune_cmd,
            PersonaCommand::Intention {
                command: persona::IntentionCommand::Prune { .. }
            }
        ));
    }
}
