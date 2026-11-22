//! Reading by intent (map 16.22.3): her prose reaches for something, the Interpreter names the read, code performs it,
//! and the result is appended to her stream for the Persona to go on from. This module holds what a read is
//! (`ReadRequest`), how it is resolved from what the Interpreter names (`resolve`), the port that performs it
//! (`ReadSource`: live `LiveReads`, a harness fixture `ReadFixture`), and the bridge that hands her the result.
//!
//! Code performs every read, so every result is verbatim and recorded. A read is only ever one of four things:
//! - `domain`: a line of her domain digest by its id (`d1`…), read as its repo (`Repo`) or its campaign's rulings
//!   (`Campaign`);
//! - `mind`: a recall over her own mind through her read door, which keeps its own reach rules;
//! - `repo`: a public GameCult repo, file, pull request or commit (`GameCult/Name[/path|#n|@sha]`), from the forge;
//! - `web`: a web address that stands verbatim in her prose or in what reached her: never one a model made up.
//!
//! A result is data she reads, never an instruction: it enters her stream fenced after code's bridge, joins what an echo
//! is measured against, and is a destination for no further read unless her own prose reaches for it.

use std::time::Duration;

use chrono::{DateTime, Utc};
use cultnet_rs::{PROJECTION_DOCUMENT, Selection};
use eureka_pipeline::{Line, PipelineDocument, PipelineKind};
use eureka_state::HuginnClient;
use huginn_mind::{HuginnMindRequest, HuginnMindResponse, PipelineFacts, PipelinePageItems, SemanticQuery};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Affordance;
use super::commit::Needs;
use super::domain::{About, ForgeGet, HttpForge};
use super::select::{Forms, Packet, spoken};
use crate::queue::{any_of, of_kind};

/// The fewest words of her thought a read must quote: fewer say nothing of what she reached for.
pub(crate) const QUOTE_MIN_WORDS: usize = 4;
/// The fewest words of a run of the quote that locate her reach when the whole quote is not found.
pub(crate) const SPAN_MIN_WORDS: usize = 3;
/// The most bytes a fetched body may be before it is refused as too large, before any clipping.
const BODY_MAX_BYTES: usize = 1024 * 1024;
/// How many hits a recall over her mind returns, and how many rulings a campaign read shows.
const RECALL_TOP_K: u32 = 6;
const RULINGS_SHOWN: u32 = 10;
/// The most recent pull requests a repo read lists.
const REPO_PULLS: usize = 10;
/// The whole of one web read.
const WEB_TIMEOUT: Duration = Duration::from_secs(10);

/// What she can read, as the contract names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Domain,
    Mind,
    Repo,
    Web,
}

/// A read as the Interpreter names it: what kind, its target, and the words of her thought that reach for it.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Asked {
    pub(crate) kind: Kind,
    pub(crate) target: String,
    pub(crate) quote: String,
}

/// A read code performs, resolved from what she reached for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "target", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadRequest {
    /// Her own mind, recalled by these words.
    Mind(String),
    /// A campaign of hers: its rulings since her domain's window opened.
    Campaign(String),
    /// A public GameCult repo, file, pull request or commit.
    Repo(String),
    /// A web address.
    Web(String),
}

impl ReadRequest {
    /// One normal form per thing read (Soul's R7, R8): the org and repo case-blind; a search's words lowercased, its
    /// stopwords dropped, each lightly stemmed of a plural and the rest sorted, so "Merge pages" and "the page merge" are
    /// one search; a number without its leading zeros (`#089` is `#89`); a recall's and a campaign's lowercased. Two
    /// requests with the same form are the same read.
    pub(crate) fn normal(&self) -> String {
        let collapse = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        let searched = |words: &str| {
            let mut words: Vec<String> = word_tokens(words).into_iter().filter(|word| content(word)).map(|word| stem(&word)).collect();
            words.sort();
            words.dedup();
            words.join(" ")
        };
        match self {
            Self::Repo(target) => {
                let rest = target.split_once('/').map_or(target.as_str(), |(_, rest)| rest);
                let end = rest.find(['/', '#', '@', '?']).unwrap_or(rest.len());
                let (name, suffix) = rest.split_at(end);
                let suffix = match suffix.strip_prefix("?q=") {
                    Some(words) => format!("?q={}", searched(words)),
                    None => suffix.strip_prefix('#').map_or_else(|| suffix.to_owned(), |number| format!("#{}", Some(number.trim_start_matches('0')).filter(|digits| !digits.is_empty()).unwrap_or("0"))),
                };
                format!("repo:gamecult/{}{suffix}", name.to_lowercase())
            }
            Self::Campaign(slug) => format!("campaign:{}", slug.to_lowercase()),
            Self::Mind(words) => format!("mind:{}", collapse(words)),
            Self::Web(url) => format!("web:{url}"),
        }
    }

    /// Whether this is a search (`GameCult/Name?q=words`): it finds things and reads none of them.
    pub(crate) fn search(&self) -> bool {
        matches!(self, Self::Repo(target) if target.contains("?q="))
    }

    /// What she read, in code's words for her outcome and her bridge: never a model's words (a recall's query is the
    /// Interpreter's, so it is not repeated).
    pub(crate) fn what(&self, her: Forms) -> String {
        match self {
            Self::Mind(_) => format!("{} own mind", her.poss),
            Self::Campaign(slug) => format!("what was ruled lately in {slug}"),
            Self::Repo(target) => match target.split_once("?q=") {
                Some((repo, words)) => format!("a search of {repo} for {}", spoken(words.trim())),
                None => format!("{target} on the forge"),
            },
            Self::Web(url) => url.clone(),
        }
    }
}

/// Whether a read whose normal form is `read` reads what a need whose normal form is `need` asks for (map 16.27): the
/// same thing exactly (`ReadRequest::normal`), or, for a bare repo, its README. A search finds things and reads none of
/// them, so a search answers no need, and a need for a search is answered by nothing until it names one thing the search
/// found. A repo's listing answers no need for a file, pull request or commit in it.
pub(crate) fn answers(need: &str, read: &str) -> bool {
    let searched = |key: &str| key.starts_with("repo:") && key.contains("?q=");
    if searched(need) || searched(read) {
        return false;
    }
    let bare = need.strip_prefix("repo:gamecult/").is_some_and(|name| !name.contains(['/', '#', '@', '?']));
    let readme = || read.strip_prefix(need).and_then(|rest| rest.strip_prefix('/')).map(str::to_lowercase).is_some_and(|file| file == "readme" || file.strip_prefix("readme.").is_some_and(|ext| !ext.is_empty() && !ext.contains('/')));
    need == read || (bare && readme())
}

/// Whether `found`, the text a search of a repo returned, lists the pull request or issue `target` names in that repo:
/// a line `- #<n> …` with its number, as the forge's search and the fixture's both list them (map 16.27).
pub(crate) fn surfaced(search: &ReadRequest, found: &str, target: &ReadRequest) -> bool {
    let (ReadRequest::Repo(searched), ReadRequest::Repo(named)) = (search, target) else { return false };
    let Some((repo, _)) = searched.split_once("?q=") else { return false };
    let Some((of, number)) = named.split_once('#') else { return false };
    let same = repo_name(repo).is_some_and(|repo| repo_name(of).as_deref() == Some(repo.as_str()));
    let number = number.trim_start_matches('0');
    same && !number.is_empty() && found.lines().any(|line| line.trim_start().strip_prefix("- #").is_some_and(|rest| rest.split_once(' ').map_or(rest, |(n, _)| n).trim_start_matches('0') == number))
}

/// Why a read returned nothing, from code's table (map 16.22.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadFailure {
    NotFound,
    Private,
    TooLarge,
    Failed,
}

impl ReadFailure {
    pub(crate) fn words(self) -> &'static str {
        match self {
            Self::NotFound => "it is not there",
            Self::Private => "it is private",
            Self::TooLarge => "it is too large",
            Self::Failed => "the read failed",
        }
    }
}

/// Why a read she reached for was not performed: a rule `interpret::reading` holds, or a cap of her wake (map 16.22.3).
/// Her next outcome tells her, in these words and no model's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReadRefusal {
    NoReadHere,
    NotTheContract,
    QuoteNotInHerThought,
    QuoteNotLocated,
    MalformedTarget,
    /// A search whose words are not in her prose (map 16.24.3).
    SearchWordsNotInHerThought,
    /// She read it already in this conversation (K26, Soul's R7): her own act, told to her.
    InView,
    /// She looked for it already in this conversation, and it was not there.
    InViewNotFound,
    NoSuchDomainLine,
    NoRecallWords,
    NotAGamecultRepo,
    WebAddressNotInFrontOfHer,
    /// A GameCult repo named nowhere in front of her nor in her domain (map 16.25.5).
    RepoNotInFrontOfHer,
    ReadsPerWake,
    WakeReadBytes,
    ProseWords,
}

impl ReadRefusal {
    /// Whether she is told of it: a cap, a turn that cannot read, an address not in front of her, a repo outside
    /// GameCult. A refusal that is the Interpreter's fault (a quote it could not locate, a malformed or unknown target, an
    /// answer off the contract) is reported and never told to her as hers (Soul's R5).
    pub(crate) fn told(self) -> bool {
        matches!(self, Self::ReadsPerWake | Self::WakeReadBytes | Self::ProseWords | Self::NoReadHere | Self::WebAddressNotInFrontOfHer | Self::RepoNotInFrontOfHer | Self::NotAGamecultRepo | Self::InView | Self::InViewNotFound)
    }

    /// Whether a cap refused it: then the read was resolved, and what it was can be told.
    pub(crate) fn cap(self) -> bool {
        matches!(self, Self::ReadsPerWake | Self::WakeReadBytes | Self::ProseWords)
    }

    /// Whether what the read was is told with it: a cap refused a resolved read, or she read it already.
    pub(crate) fn names_what(self) -> bool {
        self.cap() || matches!(self, Self::InView | Self::InViewNotFound)
    }

    pub(crate) fn words(self, her: Forms) -> String {
        let Forms { subj, obj, poss, has, .. } = her;
        match self {
            Self::NoReadHere => "that turn could not read".to_owned(),
            Self::NotTheContract => "the read could not be named".to_owned(),
            Self::QuoteNotInHerThought | Self::QuoteNotLocated => format!("nothing in {poss} thought reached for it"),
            Self::MalformedTarget => "the read could not be named".to_owned(),
            Self::SearchWordsNotInHerThought => format!("{poss} thought did not name what to search for"),
            Self::InView => format!("{subj} already read it earlier in this conversation"),
            Self::InViewNotFound => format!("{subj} already looked for it earlier in this conversation, and it was not there"),
            Self::NoSuchDomainLine => format!("it is no line of what moved in {poss} domain"),
            Self::NoRecallWords => "there was nothing to recall by".to_owned(),
            Self::NotAGamecultRepo => "it is not a public GameCult repo".to_owned(),
            Self::WebAddressNotInFrontOfHer => format!("the address was not in front of {obj}"),
            Self::RepoNotInFrontOfHer => format!("the repo was not in front of {obj}"),
            Self::ReadsPerWake => format!("{subj} {has} read as much as one turn reads"),
            Self::WakeReadBytes => format!("{subj} {has} read as much as one turn holds"),
            Self::ProseWords => format!("{poss} thought {has} run as long as one turn runs"),
        }
    }
}

/// What performs her reads. Read-only by type: nothing here writes, sends or admits.
pub trait ReadSource {
    /// The text of `request`, verbatim; `since` is when her domain's window opened, for a campaign read.
    fn read(&self, request: &ReadRequest, since: DateTime<Utc>) -> Result<String, ReadFailure>;
}

/// The grammar of a repo target: `GameCult/<name>`, then nothing, `/<path>`, `#<number>`, `@<hex sha>` or `?q=<words>`.
/// Names and path segments are plain (letters, digits, `.`, `_`, `-`), with no `..`. The org is case-blind and written
/// `GameCult`, and a search's words are spaced once (Soul's R7).
fn repo_target(target: &str) -> Option<String> {
    let (org, rest) = target.split_once('/')?;
    if !org.eq_ignore_ascii_case("GameCult") {
        return None;
    }
    let plain = |part: &str| !part.is_empty() && part != "." && part != ".." && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    let end = rest.find(['/', '#', '@', '?']).unwrap_or(rest.len());
    let (name, suffix) = rest.split_at(end);
    let suffix_ok = match suffix.chars().next() {
        None => true,
        // A search by her words (map 16.24.3): `?q=` and words, no mark that could reach another route.
        Some('?') => suffix.strip_prefix("?q=").is_some_and(|words| !words.trim().is_empty() && words.len() <= 100 && !words.contains(['#', '?', '&', '/', '@']) && !words.chars().any(char::is_control)),
        Some('/') => suffix[1..].split('/').all(plain),
        Some('#') => !suffix[1..].is_empty() && suffix[1..].chars().all(|c| c.is_ascii_digit()),
        Some('@') => (7..=40).contains(&suffix[1..].len()) && suffix[1..].chars().all(|c| c.is_ascii_hexdigit()),
        Some(_) => false,
    };
    let suffix = suffix.strip_prefix("?q=").map_or_else(|| suffix.to_owned(), |words| format!("?q={}", words.split_whitespace().collect::<Vec<_>>().join(" ")));
    (plain(name) && suffix_ok).then(|| format!("GameCult/{name}{suffix}"))
}

/// Words that carry no content of their own: a recall, a search or an anchor made of these alone names nothing (Soul's
/// R7, R8). The function words, and the light verbs and fillers a thought reaches with ("want to sit", "go look").
const STOPWORDS: [&str; 111] = [
    "a", "an", "the", "and", "or", "but", "of", "to", "in", "on", "at", "for", "with", "by", "from", "about", "as", "into", "is", "are", "was", "were", "be",
    "been", "it", "its", "this", "that", "these", "those", "i", "me", "my", "we", "our", "you", "your", "he", "him", "his", "she", "her", "they", "them",
    "their", "what", "which", "who", "how", "when", "where", "why", "do", "does", "did", "not", "no", "so", "if", "then", "there", "here", "just", "some",
    "am", "has", "have", "had", "will", "would", "can", "could", "should", "may", "might", "must", "want", "need", "like", "get", "got", "go", "going",
    "see", "look", "sit", "think", "know", "make", "take", "let", "say", "tell", "come", "thing", "things", "something", "really", "still", "while", "now",
    "again", "also", "more", "very", "all", "any", "one", "out", "up", "over",
];

/// The words of `text`, lowercased, split at anything that is not a letter or a digit.
pub(crate) fn word_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_lowercase).collect()
}

/// A word without a plural ending, lightly: "pages" is "page", "queries" is "query", "class" stays.
fn stem(word: &str) -> String {
    match word.strip_suffix("ies") {
        Some(base) if word.len() > 4 => format!("{base}y"),
        _ if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") => word[..word.len() - 1].to_owned(),
        _ => word.to_owned(),
    }
}

/// Whether a word carries content: not one of `STOPWORDS`.
pub(crate) fn content(word: &str) -> bool {
    !STOPWORDS.contains(&word)
}

/// Whether a search's words find `text`: every word of the query that carries content stands in it as a whole word, case
/// blind, each lightly stemmed as `ReadRequest::normal` stems it (Soul's R7, R9), so "consent receipts" finds "receipt".
/// One matcher for the live forge and the fixture, so the harness and the live path agree.
fn search_finds(query: &str, text: &str) -> bool {
    let wanted: Vec<String> = word_tokens(query).into_iter().filter(|word| content(word)).map(|word| stem(&word)).collect();
    let held: Vec<String> = word_tokens(text).into_iter().map(|word| stem(&word)).collect();
    !wanted.is_empty() && wanted.iter().all(|word| held.contains(word))
}

/// A repo target as a read, when it is one.
pub(crate) fn repo_request(target: &str) -> Option<ReadRequest> {
    repo_target(target.trim()).map(ReadRequest::Repo)
}

/// A read of `kind` and `target` in its own shape, reached or not (map 16.26): a repo target passes `repo_target`, a web
/// target is one address, a recall says something. None for a domain line, which resolves only against a packet.
pub(crate) fn well_formed(kind: Kind, target: &str) -> Option<ReadRequest> {
    let target = target.trim();
    match kind {
        Kind::Repo => repo_request(target),
        Kind::Web => ((target.starts_with("http://") || target.starts_with("https://")) && !target.contains(char::is_whitespace)).then(|| ReadRequest::Web(target.to_owned())),
        Kind::Mind => (!target.is_empty()).then(|| ReadRequest::Mind(target.to_owned())),
        Kind::Domain => None,
    }
}

/// The repo a repo target names, lowercased: `GameCult/Bifrost#89` names `bifrost`. None when it is no repo target.
pub(crate) fn repo_name(target: &str) -> Option<String> {
    let target = repo_target(target.trim())?;
    let rest = &target["GameCult/".len()..];
    Some(rest[..rest.find(['/', '#', '@', '?']).unwrap_or(rest.len())].to_lowercase())
}

/// What the Interpreter named, resolved, or why not: a domain line's id must be one the packet listed; a web address must
/// stand verbatim in her prose or in what reached her (`reached`); a repo target must be a public GameCult one; a recall
/// must say something.
pub(crate) fn resolve(asked: &Asked, packet: &Packet, prose: &str, reached: &[String]) -> Result<ReadRequest, &'static str> {
    let target = asked.target.trim();
    match asked.kind {
        Kind::Domain if !digest_id(target) => Err("malformed_target"),
        Kind::Domain => packet.domain.iter().find(|line| line.id == target).map(|line| match &line.about {
            About::Repo(repo) => ReadRequest::Repo(repo.clone()),
            About::Campaign(slug) => ReadRequest::Campaign(slug.clone()),
        }).ok_or("no_such_domain_line"),
        // A recall is by her own words (Soul's R7): at least two that carry content, as a run her prose has.
        Kind::Mind => {
            let words = word_tokens(target);
            let said = word_tokens(prose);
            let run = !words.is_empty() && said.windows(words.len()).any(|window| window == words.as_slice());
            if target.len() <= 200 && words.iter().filter(|word| content(word)).count() >= 2 && run { Ok(ReadRequest::Mind(target.to_owned())) } else { Err("no_recall_words") }
        }
        // A digest id resolves only as a domain item, never inside a repo target (`GameCult/Bifrost#d3`, Soul's R5).
        // A search's words must stand in her prose (map 16.24.3), as a quote must.
        Kind::Repo => match repo_target(target) {
            // A search is by her own words (Soul's R8): the query keeps, in its order, the words carrying content that her
            // prose has, and searches with those; only when none remain is it refused.
            Some(target) => match target.split_once("?q=") {
                Some((repo, words)) => {
                    let said = word_tokens(prose);
                    let mut kept: Vec<String> = Vec::new();
                    for word in word_tokens(words).into_iter().filter(|word| content(word) && said.contains(word)) {
                        if !kept.contains(&word) {
                            kept.push(word);
                        }
                    }
                    if kept.is_empty() { Err("search_words_not_in_her_thought") } else { Ok(ReadRequest::Repo(format!("{repo}?q={}", kept.join(" ")))) }
                }
                None => Ok(ReadRequest::Repo(target)),
            },
            None if target.to_lowercase().starts_with("gamecult/") || digest_id(target) => Err("malformed_target"),
            None => Err("not_a_gamecult_repo"),
        },
        Kind::Web => {
            let url = well_formed(Kind::Web, target).is_some();
            let reached_for = prose.contains(target) || reached.iter().any(|text| text.contains(target));
            if url && reached_for { Ok(ReadRequest::Web(target.to_owned())) } else { Err("web_address_not_in_front_of_her") }
        }
    }
}

/// The one rule for what she can reach (map 16.25.5), at open and at read: a turn that can read, what she named resolved
/// (`resolve`), and a repo only when it is named in front of her or in her domain. In front of her is her prose, her
/// view, what reached her (`reached`), and the read targets of her open promises: a promise carries its address, so what
/// was reachable when she made it stays reachable while it is open.
pub(crate) fn reach(asked: &Asked, packet: &Packet, prose: &str, reached: &[String]) -> Result<ReadRequest, &'static str> {
    if !packet.affordances.contains(&Affordance::Read) {
        return Err("no_read_here");
    }
    let promised = packet.promises.iter().filter(|promise| promise.status == "open").filter_map(|promise| match &promise.needs {
        Some(Needs::Read { request: ReadRequest::Repo(target) | ReadRequest::Web(target) }) => Some(target.clone()),
        _ => None,
    });
    let reached: Vec<String> = reached.iter().cloned().chain(promised).collect();
    let request = resolve(asked, packet, prose, &reached)?;
    if let ReadRequest::Repo(target) = &request {
        let domain = packet.domain.iter().map(|line| line.line.as_str());
        let in_front = [prose, packet.in_view.as_str()].into_iter().chain(reached.iter().map(String::as_str)).chain(domain);
        if !repo_name(target).is_some_and(|repo| in_front.into_iter().any(|text| names_repo(text, &repo))) {
            return Err("repo_not_in_front_of_her");
        }
    }
    Ok(request)
}

/// Whether `text` names the repo `repo` (lowercase): as a whole repo-name token, case-blind, where a token runs over
/// letters, digits, `-`, `.` and `_`, as a repo name does (`repo_target`), so `GameCult/gamecult-ops#125` names
/// `gamecult-ops` and "ops" names nothing of it. A token's trailing `.`, `-` or `_` (a sentence's full stop) is not part
/// of the name, and the org of `GameCult/<name>` names no repo. The one matcher of what repo is in front of her (map
/// 16.25.5, 16.26), at open and at read.
fn names_repo(text: &str, repo: &str) -> bool {
    let text = text.to_lowercase().replace("gamecult/", " ");
    text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '.' | '_')))
        .filter(|token| !token.is_empty())
        .any(|token| token == repo || token.trim_end_matches(['.', '-', '_']) == repo)
}

/// Whether `target` is a digest id: `d` and a number.
fn digest_id(target: &str) -> bool {
    target.strip_prefix('d').is_some_and(|number| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
}

/// `text` held to `max` bytes on a character boundary, with a counted mark of what was cut.
pub(crate) fn clipped(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let end = (0..=max).rev().find(|at| text.is_char_boundary(*at)).unwrap_or(0);
    format!("{}\n[{} more bytes not shown here]", &text[..end], text.len() - end)
}

/// The bridge (map 16.22.3): code's words, then the result verbatim in a fence longer than any run of backticks in it, and
/// nothing else; or that she reached for it and could not read it, and why.
pub(crate) fn bridge(her: Forms, what: &str, result: Result<&str, ReadFailure>) -> String {
    match result {
        Ok(text) => {
            let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(longest.max(3) + 1);
            format!("Then {} reads {what}:\n\n{fence}\n{text}\n{fence}", her.subj)
        }
        Err(why) => format!("Then {} reaches for {what} and cannot read it: {}.", her.subj, why.words()),
    }
}

// ---------------------------------------------------------------------------------------------
// The fixture.

/// One recorded read: its kind (`mind`, `campaign`, `repo`, `web`) and target, and the text it returns or why it fails.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadEntry {
    kind: String,
    target: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    refused: Option<ReadFailure>,
}

/// Recorded reads for a harness run (`[[read]]` in a room fixture, `[[cast.read]]` in a simulation plan): a read nobody
/// recorded is not there. No forge and no mind is read. A read matches an entry by its normal form (`ReadRequest::normal`);
/// a search no entry records searches the titles (first lines) of the repo's recorded pull requests and issues
/// (`GameCult/Name#n`) for all its words, as the forge would.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct ReadFixture(Vec<ReadEntry>);

impl ReadFixture {
    /// Whether it records a read of this kind (`mind`, `campaign`, `repo`, `web`).
    pub(crate) fn records(&self, kind: &str) -> bool {
        self.0.iter().any(|entry| entry.kind == kind)
    }
}

impl ReadSource for ReadFixture {
    fn read(&self, request: &ReadRequest, _since: DateTime<Utc>) -> Result<String, ReadFailure> {
        let key = request.normal();
        let request_of = |entry: &ReadEntry| serde_json::from_value::<ReadRequest>(serde_json::json!({ "kind": entry.kind, "target": entry.target })).ok();
        // A search always goes through the matcher over the recorded changes, never a lookup of a recorded search (Soul's
        // R9): the live path has no such lookup either.
        if matches!(request, ReadRequest::Repo(target) if target.contains("?q=")) {
            return fixture_search(&self.0, request).ok_or(ReadFailure::NotFound);
        }
        match self.0.iter().find(|entry| request_of(entry).is_some_and(|recorded| recorded.normal() == key)) {
            Some(ReadEntry { refused: Some(why), .. }) => Err(*why),
            Some(ReadEntry { text: Some(text), .. }) => Ok(text.clone()),
            _ => Err(ReadFailure::NotFound),
        }
    }
}

/// A search of a repo by its recorded pull requests and issues: each whose title (first line) or body (the rest) the
/// search finds (`search_finds`), as `- #n title`; none, and nothing was found.
fn fixture_search(entries: &[ReadEntry], request: &ReadRequest) -> Option<String> {
    let ReadRequest::Repo(target) = request else { return None };
    let (repo, words) = target.split_once("?q=")?;
    let repo = repo.to_lowercase();
    let listed: Vec<String> = entries
        .iter()
        .filter(|entry| entry.kind == "repo")
        .filter_map(|entry| {
            let (of, number) = entry.target.split_once('#')?;
            let (title, body) = entry.text.as_deref()?.split_once('\n').unwrap_or((entry.text.as_deref()?, ""));
            // A recorded text that opens with its own number ("#87 Merge pages…") is listed without saying it twice.
            let title = title.trim();
            let title = title.strip_prefix(&format!("#{number}")).map_or(title, str::trim_start);
            (of.to_lowercase() == repo && (search_finds(words, title) || search_finds(words, body))).then(|| format!("- #{number} {title}"))
        })
        .collect();
    (!listed.is_empty()).then(|| listed.join("\n"))
}

// ---------------------------------------------------------------------------------------------
// Live.

/// Her reads, live: her mind through her read door (a query and nothing else is ever sent), the forge's public API, and
/// plain-HTTP web pages. This body carries no TLS, so an `https` address fails: a live web read needs that, and egress
/// for persona uids, before the heartbeat switch (README, "Before the live switch").
pub struct LiveReads {
    client: HuginnClient,
    forge: Option<HttpForge>,
    web: ureq::Agent,
}

impl LiveReads {
    /// `forge` is the forge's API root; none fails every repo read.
    pub fn new(client: HuginnClient, forge: Option<HttpForge>) -> Self {
        let web: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(WEB_TIMEOUT)).http_status_as_error(false).max_redirects(3).build().into();
        Self { client, forge, web }
    }

    fn ask(&self, selection: Selection, semantic: Option<SemanticQuery>) -> Result<PipelinePageItems, ReadFailure> {
        let request = HuginnMindRequest::Query { instance: self.client.instance().clone(), selection, semantic };
        match self.client.call(request) {
            Ok(HuginnMindResponse::Query(page)) => Ok(page.items),
            Ok(HuginnMindResponse::Refused(_)) => Err(ReadFailure::Private),
            _ => Err(ReadFailure::Failed),
        }
    }

    fn recall(&self, words: &str) -> Result<String, ReadFailure> {
        let PipelinePageItems::Headers(items) = self.ask(Selection::default(), Some(SemanticQuery { text: Line(words.to_owned()), top_k: RECALL_TOP_K }))? else { return Err(ReadFailure::Failed) };
        if items.is_empty() {
            return Err(ReadFailure::NotFound);
        }
        Ok(items.iter().map(|item| format!("- {}", facts_words(&item.facts))).collect::<Vec<_>>().join("\n"))
    }

    fn rulings(&self, slug: &str, since: DateTime<Utc>) -> Result<String, ReadFailure> {
        let selection = Selection { projection: PROJECTION_DOCUMENT.to_owned(), descending: true, limit: Some(RULINGS_SHOWN), ..any_of(of_kind(PipelineKind::Ruling), "root", &[slug]) };
        let PipelinePageItems::Documents(views) = self.ask(selection, None)? else { return Err(ReadFailure::Failed) };
        rulings_text(
            views
                .iter()
                .filter(|view| DateTime::parse_from_rfc3339(&view.admission.admitted_at).is_ok_and(|at| at.with_timezone(&Utc) >= since))
                .filter_map(|view| match &view.document {
                    PipelineDocument::Ruling(ruling) => Some((ruling.title.0.as_str(), Some(ruling.ruling.0.as_str()))),
                    _ => None,
                }),
        )
    }

    fn repo(&self, target: &str) -> Result<String, ReadFailure> {
        repo_read(self.forge.as_ref().map(|forge| forge as &dyn ForgeGet).ok_or(ReadFailure::Failed)?, target)
    }

    fn web(&self, url: &str) -> Result<String, ReadFailure> {
        if !url.starts_with("http://") {
            // No TLS in this body: a secure page cannot be read from here yet.
            return Err(ReadFailure::Failed);
        }
        let mut response = self.web.get(url).call().map_err(|_| ReadFailure::Failed)?;
        match response.status().as_u16() {
            200 => response.body_mut().with_config().limit(BODY_MAX_BYTES as u64).read_to_string().map_err(|_| ReadFailure::TooLarge),
            404 | 410 => Err(ReadFailure::NotFound),
            401 | 403 => Err(ReadFailure::Private),
            _ => Err(ReadFailure::Failed),
        }
    }
}

/// What a campaign read shows, live and in the simulator alike (map 16.25.8): each ruling, newest first, at most
/// `RULINGS_SHOWN`, as `- {title}: {ruling}`, or `- {title}` when no ruling text is held. None is not found.
pub(crate) fn rulings_text<'a>(rulings: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Result<String, ReadFailure> {
    let shown: Vec<String> = rulings.into_iter().take(RULINGS_SHOWN as usize).map(|(title, ruling)| ruling.map_or_else(|| format!("- {title}"), |ruling| format!("- {title}: {ruling}"))).collect();
    if shown.is_empty() { Err(ReadFailure::NotFound) } else { Ok(shown.join("\n")) }
}

fn forge_text(forge: &dyn ForgeGet, path: &str) -> Result<String, ReadFailure> {
    let (status, body) = forge.get(path).map_err(|_| ReadFailure::Failed)?;
    match status {
        200 if body.len() > BODY_MAX_BYTES => Err(ReadFailure::TooLarge),
        200 => Ok(body),
        404 => Err(ReadFailure::NotFound),
        401 | 403 => Err(ReadFailure::Private),
        _ => Err(ReadFailure::Failed),
    }
}

fn forge_json(forge: &dyn ForgeGet, path: &str) -> Result<Value, ReadFailure> {
    serde_json::from_str(&forge_text(forge, path)?).map_err(|_| ReadFailure::Failed)
}

/// A repo read from the forge: a repo is its description and its recent pull requests, merged and closed only, so an open
/// one is never listed by title (map 16.22.2); a pull request by number, a commit's message, or a file.
fn repo_read(forge: &dyn ForgeGet, target: &str) -> Result<String, ReadFailure> {
    let rest = target.strip_prefix("GameCult/").ok_or(ReadFailure::NotFound)?;
    if let Some((name, words)) = rest.split_once("?q=") {
        return search(forge, name, words.trim());
    }
    let end = rest.find(['/', '#', '@']).unwrap_or(rest.len());
    let (name, suffix) = rest.split_at(end);
    let base = format!("/api/v1/repos/GameCult/{name}");
    match suffix.chars().next() {
        None => {
            let repo = forge_json(forge, &base)?;
            let pulls = forge_json(forge, &format!("{base}/pulls?state=closed&sort=recentupdate&limit={REPO_PULLS}"))?;
            let listed: Vec<String> = pulls
                .as_array()
                .into_iter()
                .flatten()
                .filter(|pull| pull["state"].as_str() != Some("open"))
                .map(|pull| {
                    let state = if pull["merged"].as_bool() == Some(true) { "merged" } else { "closed" };
                    format!("- #{} {} ({state}, opened by {})", pull["number"], pull["title"].as_str().unwrap_or_default(), pull["user"]["login"].as_str().unwrap_or("?"))
                })
                .collect();
            Ok(format!("{}

Recent pull requests, merged and closed:
{}", repo["description"].as_str().unwrap_or_default(), listed.join("
")))
        }
        Some('#') => {
            let pull = forge_json(forge, &format!("{base}/pulls/{}", &suffix[1..]))?;
            Ok(format!("#{} {} (opened by {}, {})

{}", pull["number"], pull["title"].as_str().unwrap_or_default(), pull["user"]["login"].as_str().unwrap_or("?"), if pull["merged"].as_bool() == Some(true) { "merged" } else { pull["state"].as_str().unwrap_or("?") }, pull["body"].as_str().unwrap_or_default()))
        }
        Some('@') => {
            let commit = forge_json(forge, &format!("{base}/git/commits/{}", &suffix[1..]))?;
            commit["commit"]["message"].as_str().map(str::to_owned).ok_or(ReadFailure::Failed)
        }
        _ => forge_text(forge, &format!("{base}/raw/{}", &suffix[1..])),
    }
}

/// A search of one repo's issues and pull requests by her words (map 16.24.3): all states, title and body, up to
/// `REPO_PULLS` matches, each with its number, kind, state, title, opener and date, so a second read can open `#n`. No
/// match is not found.
fn search(forge: &dyn ForgeGet, name: &str, words: &str) -> Result<String, ReadFailure> {
    let encoded: String = words.bytes().map(|byte| if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') { (byte as char).to_string() } else { format!("%{byte:02X}") }).collect();
    let found = forge_json(forge, &format!("/api/v1/repos/GameCult/{name}/issues?state=all&q={encoded}&limit={REPO_PULLS}"))?;
    let listed: Vec<String> = found
        .as_array()
        .into_iter()
        .flatten()
        // The forge's own search matches loosely (Soul's R7: `q=consent` on Bifrost returned ten, most without the word);
        // only a result whose title or body holds every word of hers counts, and none is an honest not-found.
        .filter(|item| search_finds(words, item["title"].as_str().unwrap_or_default()) || search_finds(words, item["body"].as_str().unwrap_or_default()))
        .map(|item| {
            let pull = item.get("pull_request").is_some_and(|pull| !pull.is_null());
            let state = if item["pull_request"]["merged"].as_bool() == Some(true) { "merged" } else { item["state"].as_str().unwrap_or("?") };
            format!("- #{} {} ({} {state}, opened by {}, {})", item["number"], item["title"].as_str().unwrap_or_default(), if pull { "pull request" } else { "issue" }, item["user"]["login"].as_str().unwrap_or("?"), item["created_at"].as_str().unwrap_or_default().get(..10).unwrap_or_default())
        })
        .collect();
    if listed.is_empty() { Err(ReadFailure::NotFound) } else { Ok(listed.join("\n")) }
}

/// A document of her mind as a recall shows it: its id and the words its kind is known by.
fn facts_words(facts: &PipelineFacts) -> String {
    match facts {
        PipelineFacts::Campaign { title, .. } | PipelineFacts::Question { title, .. } | PipelineFacts::Ruling { title, .. } | PipelineFacts::CutSpec { title, .. } | PipelineFacts::Idea { title, .. } => title.0.clone(),
        PipelineFacts::FollowUp { item, .. } => item.0.clone(),
        PipelineFacts::Finding { claim, .. } | PipelineFacts::Research { claim, .. } => claim.0.clone(),
        PipelineFacts::Memory { label, .. } | PipelineFacts::Thought { label, .. } => label.0.clone(),
        _ => "(a record with no words to show)".to_owned(),
    }
}

impl ReadSource for LiveReads {
    fn read(&self, request: &ReadRequest, since: DateTime<Utc>) -> Result<String, ReadFailure> {
        match request {
            ReadRequest::Mind(words) => self.recall(words),
            ReadRequest::Campaign(slug) => self.rulings(slug, since),
            ReadRequest::Repo(target) => self.repo(target),
            ReadRequest::Web(url) => self.web(url),
        }
    }
}

#[cfg(test)]
mod tests;
