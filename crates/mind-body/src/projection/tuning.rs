//! `persona-tuning.toml`: every knob of the Select stage, the Projector, the Persona stage and the Interpreter, read at
//! each wake.
//!
//! The file is optional. Absent, the code's defaults hold and the source reads `defaults`; present, every key it
//! names overrides one default and any key the code does not know refuses the file, so a mistyped experiment fails
//! loudly instead of running on the default it meant to change. A value out of its range refuses the file too.
//!
//! The SHA-256 carried with every packet is of the effective tuning, serialized whole with its defaults: a file that
//! spells out the defaults hashes as no file does, and two builds whose defaults differ hash differently.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use model_connector::CacheRetention;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where the tuning of an instance lives.
pub const TUNING_ROOT: &str = "/etc/gamecult/minds";
pub const TUNING_FILE: &str = "persona-tuning.toml";

/// The Persona stage's setting (map section 2): she continues the Projector's paragraph, her interior. It is not a reply
/// to the room. How she sets down words she would type is code's form, not this (`narrate::persona_speech_form`, map
/// 16.19.1). Every default guidance names her by `Forms` placeholders (`select::voiced`, map 16.19.7).
const PERSONA_GUIDANCE: &str = "Continue {poss} inner stream where the paragraph leaves off: {poss} own next thoughts, in the first person, in {poss} own words. This is not a message to the room. In a busy room most moments pass with nothing said.";

/// The setting the Projector renders for. No task: in the Persona-only shape nothing is work she owes.
const GUIDANCE: &str = "This person is a Mind of the GameCult swarm. {cap_subj} live{s} in its chat rooms among the operator, the other Minds and whoever drops by. Render the moment as {subj} live{s} it: who is here and how they sit with {obj}, what {subj} hold{s}, what {subj} want{s}. Render the conversation as it stands. Leave out whatever the context does not carry: an absence is not part of {poss} moment. Use each person's pronouns as given.";


/// The least `here_bytes` may be: the heading, the hour and the longest mood line always fit.
pub(crate) const HERE_ROOM_MIN: usize = 256;
/// The least `outcome_bytes` may be: the heading and the longest line without her words (a failed turn's) always fit.
pub(crate) const OUTCOME_ROOM_MIN: usize = 256;
/// The most reads a wake may perform (map 16.22.3: tuning, at most 4).
const READS_PER_WAKE_MAX: usize = 4;
/// The least `domain_bytes` may be: the heading and the line counting the lines of her domain not shown always fit (I16.11).
pub(crate) const DOMAIN_ROOM_MIN: usize = 128;
/// The least `body_bytes` may be: the body heading, the longest turn line (`select::turn_words`) and one entry at the
/// standard's upper target always fit.
pub(crate) const BODY_ROOM_MIN: usize = 768;
/// The temperatures a selection may run at: colder is deterministic in all but name, hotter is noise.
const TEMPERATURE_RANGE: std::ops::RangeInclusive<f64> = 0.01..=10.0;
/// The ceiling of the messages to her: at least a long message whole, and far under the connector's 256 KiB frame, which
/// also carries the rest of the prompt.
const ADDRESSED_RANGE: std::ops::RangeInclusive<usize> = 1024..=64 * 1024;
/// The most bytes any one part of the prompt may take: with the identity, the guidance and the messages to her
/// (`ADDRESSED_RANGE`), the Projector's prompt stays far under the connector's 256 KiB frame.
const PART_BYTES_MAX: usize = 32 * 1024;
/// The most words a lived stream may be given: a thin moment gets a thin stream, and no budget needs a book.
const WORDS_MAX: usize = 2000;
/// The most room lines the group state reads: a recent window, not the room's history.
const GROUP_LINES_MAX: usize = 40;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tuning {
    pub projector: ProjectorTuning,
    pub persona: PersonaTuning,
    pub interpreter: InterpreterTuning,
    pub agent: AgentTuning,
    pub select: SelectTuning,
    pub lens: LensWeights,
    /// Each person's pronouns by Matrix id, for everyone the packet names: the persona schema has no pronoun field for
    /// another person. A file's table replaces this one whole; anyone not listed is they/them.
    pub pronouns: BTreeMap<String, String>,
}

/// The swarm's people as of 2026-11-20 (operator's word): she for the operator and five Minds, he for Heimdall and Deru,
/// any for Void, rendered they/them.
const PRONOUNS: [(&str, &str); 10] = [
    ("@meta:gamecult.org", "she/her"),
    ("@libby:gamecult.org", "she/her"),
    ("@kiko:gamecult.org", "she/her"),
    ("@aqua:gamecult.org", "she/her"),
    ("@weksa:gamecult.org", "she/her"),
    ("@nibu:gamecult.org", "she/her"),
    ("@eureka:gamecult.org", "she/her"),
    ("@heimdall:gamecult.org", "he/him"),
    ("@void:gamecult.org", "they/them (any pronouns)"),
    ("@deru:gamecult.org", "he/him"),
];

impl Default for Tuning {
    fn default() -> Self {
        Self {
            projector: ProjectorTuning::default(),
            persona: PersonaTuning::default(),
            interpreter: InterpreterTuning::default(),
            agent: AgentTuning::default(),
            select: SelectTuning::default(),
            lens: LensWeights::default(),
            pronouns: PRONOUNS.iter().map(|(id, pronouns)| ((*id).to_owned(), (*pronouns).to_owned())).collect(),
        }
    }
}

/// The Projector's call: its model, its domain guidance and its word budgets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectorTuning {
    pub model: String,
    pub guidance: String,
    /// The lived stream's words on a chat, follow-up or reflection turn.
    pub words: usize,
    /// On a beat: a thin moment gets a thin stream.
    pub beat_words: usize,
}

/// The Persona stage's call: its model, its voice and setting guidance and its word budget (map section 3.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PersonaTuning {
    pub model: String,
    pub guidance: String,
    pub words: usize,
}

/// Her agent's turn (map 16.38.6, 16.38.10): the model, the bounds that are enforced in code (`agent::step`), the price table
/// they are priced by, and when her session's cache is taken to be cold. Prices are USD per million tokens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentTuning {
    pub model: String,
    /// The most tool calls a wake runs, and the most model calls it makes.
    pub tool_calls: usize,
    pub model_calls: usize,
    /// The most a wake may spend, and the most a Mind may spend in a UTC day, summed from her trace.
    pub wake_usd: f64,
    pub day_usd: f64,
    /// The prompt size past which her session is discarded and re-seeded.
    pub max_session_tokens: u64,
    /// The cache the session's prefix asks for.
    pub retention: CacheRetention,
    /// How long each retention keeps a cache, in seconds, from the provider's table.
    pub ttl_s: CacheTtl,
    /// The provider's least cacheable prefix, in tokens: below it a read of 0 says nothing.
    pub cache_min_tokens: u64,
    pub prices: BTreeMap<String, Price>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CacheTtl {
    pub short: u64,
    pub long: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    /// A write to the 5-minute cache, and to the 1-hour cache.
    pub cache_write_short: f64,
    pub cache_write_long: f64,
}

impl Price {
    /// What a million tokens written to the cache of `retention` cost.
    pub(crate) fn cache_write(self, retention: CacheRetention) -> f64 {
        match retention {
            CacheRetention::Short => self.cache_write_short,
            CacheRetention::Long => self.cache_write_long,
        }
    }
}

impl Default for CacheTtl {
    fn default() -> Self {
        Self { short: 300, long: 3600 }
    }
}

impl Default for AgentTuning {
    fn default() -> Self {
        // Claude Sonnet 5.5 at the pricing page (platform.claude.com, 2026-11-29): $2 in, $10 out, $0.10 a cache hit, $2.50 a 5-minute write, $4 a 1-hour write.
        let sonnet = Price { input: 2.0, output: 10.0, cache_read: 0.10, cache_write_short: 2.50, cache_write_long: 4.0 };
        Self {
            model: "claude-sonnet-5-5".into(),
            tool_calls: 8,
            model_calls: 10,
            wake_usd: 0.40,
            day_usd: 3.00,
            max_session_tokens: 80_000,
            retention: CacheRetention::Long,
            ttl_s: CacheTtl::default(),
            cache_min_tokens: 2048,
            prices: BTreeMap::from([("claude-sonnet-5-5".to_owned(), sonnet)]),
        }
    }
}

impl AgentTuning {
    /// The price of `model`'s tokens, USD per call: the table's entry, or the dearest entry when the model is not listed.
    pub(crate) fn price(&self, model: &str) -> Price {
        self.prices.get(model).copied().unwrap_or_else(|| {
            self.prices.values().copied().fold(Price { input: 0.0, output: 0.0, cache_read: 0.0, cache_write_short: 0.0, cache_write_long: 0.0 }, |a, b| Price { input: a.input.max(b.input), output: a.output.max(b.output), cache_read: a.cache_read.max(b.cache_read), cache_write_short: a.cache_write_short.max(b.cache_write_short), cache_write_long: a.cache_write_long.max(b.cache_write_long) })
        })
    }

    /// How long a cache of `retention` lives, in seconds.
    pub(crate) fn ttl(&self, retention: CacheRetention) -> u64 {
        match retention {
            CacheRetention::Short => self.ttl_s.short,
            CacheRetention::Long => self.ttl_s.long,
        }
    }

    fn validate(&self) -> Result<()> {
        if self.model.trim().is_empty() {
            bail!("agent.model must name a model");
        }
        if !self.prices.contains_key(&self.model) {
            bail!("agent.prices has no entry for agent.model {}: a cap cannot be priced without one", self.model);
        }
        for (model, price) in &self.prices {
            if ![price.input, price.output, price.cache_read, price.cache_write_short, price.cache_write_long].iter().all(|usd| usd.is_finite() && *usd >= 0.0) {
                bail!("agent.prices.{model} must be finite and not negative");
            }
        }
        if !(1..=AGENT_CALLS_MAX).contains(&self.tool_calls) || !(1..=AGENT_CALLS_MAX).contains(&self.model_calls) {
            bail!("agent.tool_calls and agent.model_calls must be from 1 to {AGENT_CALLS_MAX}");
        }
        let usd = |name: &str, value: f64, most: f64| if value.is_finite() && value > 0.0 && value <= most { Ok(()) } else { Err(anyhow::anyhow!("{name} must be above 0 and at most {most}, not {value}")) };
        usd("agent.wake_usd", self.wake_usd, AGENT_WAKE_USD_MAX)?;
        usd("agent.day_usd", self.day_usd, AGENT_DAY_USD_MAX)?;
        if self.wake_usd > self.day_usd {
            bail!("agent.wake_usd must be at most agent.day_usd");
        }
        if self.max_session_tokens == 0 || self.cache_min_tokens == 0 {
            bail!("agent.max_session_tokens and agent.cache_min_tokens must be above 0");
        }
        if self.ttl_s.short <= CACHE_MARGIN_S || self.ttl_s.long <= CACHE_MARGIN_S {
            bail!("agent.ttl_s must be above {CACHE_MARGIN_S} seconds: a session is discarded that long before its cache ends");
        }
        Ok(())
    }
}

/// A session is discarded this long before its cache is due to end: a call that starts inside it may not finish inside the cache.
pub(crate) const CACHE_MARGIN_S: u64 = 60;
/// The most calls of either kind a wake may be tuned to, and the most it and a day may be tuned to spend: a mistyped bound fails
/// the file, never the budget.
const AGENT_CALLS_MAX: usize = 32;
const AGENT_WAKE_USD_MAX: f64 = 5.0;
const AGENT_DAY_USD_MAX: f64 = 50.0;

/// The selection: its temperature and inclusion, its budgets, its half-life, the freshness decay and the pool caps.
///
/// The `*_bytes` of the identity, a bond, an item and each section are guards, not focus controls (map 16.8): a seed
/// written to the Persona State Standard's targets never meets them. Focus is the pool caps', the word budgets' and the
/// Projector frame's. Each section has its own guard and none is another's (map 16.19.4): the people's is derived,
/// `people_full` bond lines of `bond_summary_bytes` and their heads; no one number caps the whole prompt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SelectTuning {
    /// The softmax temperature that orders the candidates.
    pub temperature: f64,
    /// The score at which a candidate is included 63% of the time: inclusion is `1 - exp(-score / inclusion_score)`.
    pub inclusion_score: f64,
    /// Her state's notes about her, in bytes, heading included. The fill stops at the first candidate that would pass it.
    pub notes_bytes: usize,
    /// Here and now, in bytes, heading included: the hour and the mood always; then, while they fit, the pronouns, the
    /// conversation (`group_bytes`) and the names of the people present without a bond line.
    pub here_bytes: usize,
    /// What came of her last turn, in bytes, heading included: taken first, under its own guard (map 16.16).
    pub outcome_bytes: usize,
    /// Her domain in her view, in bytes, headings included (map 16.23.3): her main window on her domain, so generous, Soul's
    /// 3000 B log and a margin. A busier window does not crowd her view: it shrinks from its old end to what fits.
    pub domain_bytes: usize,
    /// What she has said and read in this conversation, in her view, in bytes, heading included (map 16.24.1): past it the
    /// window shrinks from its old end.
    pub exchange_bytes: usize,
    pub stimulus_bytes: usize,
    /// What was said to her, verbatim, for the Persona stage: on a chat turn, the room's earlier lines too, before the new
    /// ones (map 16.20.3).
    pub heard_bytes: usize,
    /// The ceiling of the messages to her, in the stimulus and in the heard lines alike: they pass the stimulus and heard
    /// caps whole, newest first, up to this, and the older ones are counted.
    pub addressed_bytes: usize,
    pub identity_bytes: usize,
    /// One bond line's summary, in bytes.
    pub bond_summary_bytes: usize,
    /// One selected item's text, in bytes.
    pub item_bytes: usize,
    /// Her body section (map 16.6): its heading, her senses and actuators and the turn line, which always fits.
    pub body_bytes: usize,
    /// freshness = base ^ (times shown in the last `freshness_window` projections); 0 never repeats an item in the window.
    pub freshness_base: f64,
    pub freshness_window: usize,
    /// People present shown with a full bond line; the rest are named.
    pub people_full: usize,
    /// The room lines a beat shows.
    pub beat_tail_lines: usize,
    /// The group state: who has been talking to whom (the Projector's room line), and the speech cues, who is waiting
    /// on her, a covered question, how long since a human spoke and how long the run of Mind lines is, for the stages
    /// that decide speech (prior art: group state in the prompt is what lets a participant judge whether to speak; map
    /// 16.20.2).
    pub group_state: bool,
    /// The room lines the group state reads.
    pub group_lines: usize,
    /// The bytes of each part of the group state: the room line and the speech cues.
    pub group_bytes: usize,
    pub caps: PoolCaps,
}

/// The most items each pool may give a packet. A maximum, never a target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PoolCaps {
    pub memories_about_present: usize,
    pub other_memories: usize,
    pub needs: usize,
    pub incubation: usize,
    pub stance: usize,
    pub value: usize,
}

/// The weighted draw of the lens a turn begins from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LensWeights {
    pub body_and_hour: f64,
    pub person_present: f64,
    pub unresolved_want: f64,
    pub memory_surfacing: f64,
    pub wondering: f64,
}

impl Default for ProjectorTuning {
    fn default() -> Self {
        Self { model: "claude-sonnet-5-5".into(), guidance: GUIDANCE.into(), words: 150, beat_words: 90 }
    }
}

/// What counts as her choosing to send a draft now (map 16.7): the experiment's lever over when a draft is said.
const INTERPRETER_GUIDANCE: &str = "A draft is speech only when {poss} prose shows {obj} choosing to send it now. Wondering whether to speak, deciding to wait or stay quiet, or saying that {subj} say{s} nothing, is not speech. An empty say list is the usual answer in a busy room.";

/// The Interpreter's speech call: its model and its guidance. The speech frame is code (`interpret`): the room and private
/// rules, attribution, choosing among her drafts and never writing her words, the contract and the gap kinds are not knobs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InterpreterTuning {
    pub model: String,
    /// What counts as her choosing to say it now, set inside the speech frame.
    pub guidance: String,
    /// Reads by intent (map 16.22.3): the most a wake performs, each result's bytes, and all results' bytes in a wake.
    /// Past any, the loop ends and the last answer is final.
    pub reads_per_wake: usize,
    pub read_bytes: usize,
    pub wake_read_bytes: usize,
}

impl Default for InterpreterTuning {
    fn default() -> Self {
        Self { model: "claude-sonnet-5-5".into(), guidance: INTERPRETER_GUIDANCE.into(), reads_per_wake: 2, read_bytes: 3000, wake_read_bytes: 6000 }
    }
}

impl Default for PersonaTuning {
    fn default() -> Self {
        Self { model: "claude-sonnet-5-5".into(), guidance: PERSONA_GUIDANCE.into(), words: 180 }
    }
}

impl Default for SelectTuning {
    fn default() -> Self {
        Self {
            temperature: 0.7,
            inclusion_score: 0.5,
            notes_bytes: 5120,
            here_bytes: 768,
            outcome_bytes: 1200,
            domain_bytes: 4000,
            exchange_bytes: 3000,
            stimulus_bytes: 1500,
            heard_bytes: 2500,
            addressed_bytes: 8 * 1024,
            identity_bytes: 700,
            bond_summary_bytes: 600,
            item_bytes: 700,
            body_bytes: 1024,
            freshness_base: 0.5,
            freshness_window: 5,
            people_full: 2,
            beat_tail_lines: 6,
            group_state: true,
            group_lines: 12,
            group_bytes: 360,
            caps: PoolCaps::default(),
        }
    }
}

impl Default for PoolCaps {
    fn default() -> Self {
        Self { memories_about_present: 2, other_memories: 2, needs: 1, incubation: 1, stance: 1, value: 1 }
    }
}

impl Default for LensWeights {
    fn default() -> Self {
        Self { body_and_hour: 1.0, person_present: 1.0, unresolved_want: 1.0, memory_surfacing: 1.0, wondering: 1.0 }
    }
}

impl Tuning {
    /// Refuses a value the stages cannot run on, naming the knob.
    pub(crate) fn validate(&self) -> Result<()> {
        let select = &self.select;
        let positive = |name: &str, value: f64| if value.is_finite() && value > 0.0 { Ok(()) } else { Err(anyhow::anyhow!("{name} must be a finite number above 0, not {value}")) };
        if !(select.temperature.is_finite() && TEMPERATURE_RANGE.contains(&select.temperature)) {
            bail!("select.temperature must be from {} to {}, not {}", TEMPERATURE_RANGE.start(), TEMPERATURE_RANGE.end(), select.temperature);
        }
        if self.projector.model.trim().is_empty() {
            bail!("projector.model must name a model");
        }
        if self.interpreter.model.trim().is_empty() {
            bail!("interpreter.model must name a model");
        }
        if self.persona.model.trim().is_empty() {
            bail!("persona.model must name a model");
        }
        self.agent.validate()?;
        if !ADDRESSED_RANGE.contains(&select.addressed_bytes) {
            bail!("select.addressed_bytes must be from {} to {}, not {}", ADDRESSED_RANGE.start(), ADDRESSED_RANGE.end(), select.addressed_bytes);
        }
        let caps = &select.caps;
        if [caps.memories_about_present, caps.other_memories, caps.needs, caps.incubation, caps.stance, caps.value].iter().all(|cap| *cap == 0) {
            bail!("select.caps are all 0: a packet could hold nothing of her");
        }
        positive("select.inclusion_score", select.inclusion_score)?;
        if !(select.freshness_base.is_finite() && (0.0..=1.0).contains(&select.freshness_base)) {
            bail!("select.freshness_base must be from 0 to 1, not {}", select.freshness_base);
        }
        for (name, bytes) in [
            ("select.notes_bytes", select.notes_bytes),
            ("select.stimulus_bytes", select.stimulus_bytes),
            ("select.heard_bytes", select.heard_bytes),
            ("select.identity_bytes", select.identity_bytes),
            ("select.bond_summary_bytes", select.bond_summary_bytes),
            ("select.item_bytes", select.item_bytes),
            ("select.group_lines", select.group_lines),
            ("select.group_bytes", select.group_bytes),
            ("projector.words", self.projector.words),
            ("projector.beat_words", self.projector.beat_words),
            ("persona.words", self.persona.words),
        ] {
            if bytes == 0 {
                bail!("{name} must be above 0");
            }
        }
        for (name, bytes) in [
            ("select.notes_bytes", select.notes_bytes),
            ("select.here_bytes", select.here_bytes),
            ("select.outcome_bytes", select.outcome_bytes),
            ("select.domain_bytes", select.domain_bytes),
            ("select.exchange_bytes", select.exchange_bytes),
            ("select.stimulus_bytes", select.stimulus_bytes),
            ("select.heard_bytes", select.heard_bytes),
            ("select.identity_bytes", select.identity_bytes),
            ("select.bond_summary_bytes", select.bond_summary_bytes),
            ("select.item_bytes", select.item_bytes),
            ("select.body_bytes", select.body_bytes),
            ("select.group_bytes", select.group_bytes),
            ("projector.guidance", self.projector.guidance.len()),
            ("persona.guidance", self.persona.guidance.len()),
            ("interpreter.guidance", self.interpreter.guidance.len()),
        ] {
            if bytes > PART_BYTES_MAX {
                bail!("{name} must be at most {PART_BYTES_MAX} bytes, not {bytes}: the prompt must fit the connector's frame");
            }
        }
        if select.group_lines > GROUP_LINES_MAX {
            bail!("select.group_lines must be at most {GROUP_LINES_MAX}, not {}", select.group_lines);
        }
        for (name, words) in [("projector.words", self.projector.words), ("projector.beat_words", self.projector.beat_words), ("persona.words", self.persona.words)] {
            if words > WORDS_MAX {
                bail!("{name} must be at most {WORDS_MAX}, not {words}");
            }
        }
        // A guard below its floor would cut what the section always carries. No guard is checked against another's.
        if select.body_bytes < BODY_ROOM_MIN {
            bail!("select.body_bytes must be at least {BODY_ROOM_MIN}, not {}: the turn line and one entry always fit", select.body_bytes);
        }
        if select.here_bytes < HERE_ROOM_MIN {
            bail!("select.here_bytes must be at least {HERE_ROOM_MIN}, not {}: the hour and the mood always fit", select.here_bytes);
        }
        if select.outcome_bytes < OUTCOME_ROOM_MIN {
            bail!("select.outcome_bytes must be at least {OUTCOME_ROOM_MIN}, not {}: what came of her last turn always has room", select.outcome_bytes);
        }
        let interpreter = &self.interpreter;
        if interpreter.reads_per_wake > READS_PER_WAKE_MAX {
            bail!("interpreter.reads_per_wake must be at most {READS_PER_WAKE_MAX}, not {}: each read costs a call and a continuation", interpreter.reads_per_wake);
        }
        if interpreter.read_bytes == 0 || interpreter.read_bytes > interpreter.wake_read_bytes || interpreter.wake_read_bytes > PART_BYTES_MAX {
            bail!("interpreter.read_bytes must be above 0 and at most interpreter.wake_read_bytes, which is at most {PART_BYTES_MAX}");
        }
        if select.domain_bytes < DOMAIN_ROOM_MIN {
            bail!("select.domain_bytes must be at least {DOMAIN_ROOM_MIN}, not {}: the line counting what of her domain is not shown always fits", select.domain_bytes);
        }
        let lens = &self.lens;
        let weights = [lens.body_and_hour, lens.person_present, lens.unresolved_want, lens.memory_surfacing, lens.wondering];
        if weights.iter().any(|weight| !weight.is_finite() || *weight < 0.0) || lens.body_and_hour <= 0.0 {
            bail!("lens weights must be finite and not negative, and lens.body_and_hour, the one lens every turn has, above 0");
        }
        Ok(())
    }

    /// The SHA-256 of the effective tuning, serialized whole.
    pub(crate) fn sha256(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        Sha256::digest(&bytes).iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// The tuning a wake ran under, and where it came from.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Loaded {
    pub tuning: Tuning,
    /// `file` or `defaults`.
    pub source: &'static str,
    /// The effective tuning's SHA-256, hex.
    pub sha256: String,
}

/// The tuning at `path`, or the defaults when no file is there. A file that cannot be read or parsed, that names a key
/// the code does not know, or that sets a value out of its range is an error: the wake does not run on a tuning nobody
/// meant.
pub fn load(path: &Path) -> Result<Loaded> {
    let (tuning, source) = match std::fs::read(path) {
        Ok(bytes) => {
            let text = std::str::from_utf8(&bytes).with_context(|| format!("the tuning {} is not UTF-8", path.display()))?;
            (toml::from_str::<Tuning>(text).with_context(|| format!("the tuning {} is not a tuning", path.display()))?, "file")
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Tuning::default(), "defaults"),
        Err(error) => return Err(error).with_context(|| format!("the tuning {} could not be read", path.display())),
    };
    tuning.validate().with_context(|| format!("the tuning {} is out of range", path.display()))?;
    let sha256 = tuning.sha256();
    Ok(Loaded { tuning, source, sha256 })
}
