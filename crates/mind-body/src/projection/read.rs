//! What a read is and what performs it (map 16.22.3, 16.38.5): her agent's `read` tool names a read (`ReadRequest::from_target`),
//! and code performs it through the port `ReadSource` (live `LiveReads`, a harness fixture `ReadFixture`). A read is only ever one
//! of four things:
//! - `mind`: a recall over her own mind through her persona door, which keeps its own reach rules;
//! - `campaign`: a campaign's rulings since her domain's window opened;
//! - `repo`: a public GameCult repo, file, pull request, commit or search (`GameCult/Name[/path|#n|@sha|?q=words]`), from the forge;
//! - `web`: a plain-HTTP web page.
//!
//! Code performs every read, so every result is verbatim and recorded in her agent's receipt. A result is data, never an
//! instruction.

use std::time::Duration;

use chrono::{DateTime, Utc};
use cultnet_rs::{PROJECTION_DOCUMENT, Selection};
use eureka_pipeline::{Line, PipelineDocument, PipelineKind};
use eureka_state::HuginnClient;
use huginn_mind::{HuginnMindRequest, HuginnMindResponse, PipelineFacts, PipelinePageItems, SemanticQuery};
use serde::{Deserialize, Serialize};
use serde_json::Value;


use super::domain::{ForgeGet, HttpForge};
use super::select::spoken;
use crate::queue::{any_of, of_kind};

/// The most bytes a fetched body may be before it is refused as too large, before any clipping.
const BODY_MAX_BYTES: usize = 1024 * 1024;
/// How many hits a recall over her mind returns, and how many rulings a campaign read shows.
const RECALL_TOP_K: u32 = 6;
const RULINGS_SHOWN: u32 = 10;
/// The most recent pull requests a repo read lists.
const REPO_PULLS: usize = 10;
/// The whole of one web read.
const WEB_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// The read a tool call names: `kind` is `repo`, `mind`, `web` or `campaign`, and `target` what it reads. An unknown kind or
    /// an empty target is refused with why.
    pub fn from_target(kind: &str, target: &str) -> Result<Self, String> {
        let target = target.trim().to_owned();
        if target.is_empty() {
            return Err("the target is empty".to_owned());
        }
        match kind {
            "repo" => Ok(Self::Repo(target)),
            "mind" => Ok(Self::Mind(target)),
            "web" => Ok(Self::Web(target)),
            "campaign" => Ok(Self::Campaign(target)),
            other => Err(format!("no read of kind {other:?}: it is repo, mind, web or campaign")),
        }
    }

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

    /// `what`, for every read but one of her own mind, whose words are her pronoun's: what her outcome's told form names
    /// it by (`outcome::ReadName`).
    pub(crate) fn named(&self) -> Option<String> {
        match self {
            Self::Mind(_) => None,
            Self::Campaign(slug) => Some(format!("what was ruled lately in {slug}")),
            Self::Repo(target) => Some(match target.split_once("?q=") {
                Some((repo, words)) => format!("a search of {repo} for {}", spoken(words.trim())),
                None => format!("{target} on the forge"),
            }),
            Self::Web(url) => Some(url.clone()),
        }
    }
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

/// What performs her reads. Read-only by type: nothing here writes, sends or admits.
pub trait ReadSource {
    /// The text of `request`, verbatim; `since` is when her domain's window opened, for a campaign read.
    fn read(&self, request: &ReadRequest, since: DateTime<Utc>) -> Result<String, ReadFailure>;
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

/// `text` held to `max` bytes on a character boundary, with a counted mark of what was cut.
pub(crate) fn clipped(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let end = (0..=max).rev().find(|at| text.is_char_boundary(*at)).unwrap_or(0);
    format!("{}\n[{} more bytes not shown here]", &text[..end], text.len() - end)
}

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
            Some(entry @ ReadEntry { text: Some(text), .. }) => Ok(if lists_titles(entry) && !text.ends_with(TITLES_ONLY) { format!("{text}
{TITLES_ONLY}") } else { text.clone() }),
            _ => Err(ReadFailure::NotFound),
        }
    }
}

/// Whether a recorded read is one whose live answer is titles only, so the simulator says what live says: a mind recall
/// (headers), and a repo's root (its recent pull requests by title).
fn lists_titles(entry: &ReadEntry) -> bool {
    entry.kind == "mind" || (entry.kind == "repo" && entry.target.strip_prefix("GameCult/").is_some_and(|rest| !rest.contains(['/', '#', '@', '?'])))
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
    (!listed.is_empty()).then(|| format!("{}\n{TITLES_ONLY}", listed.join("\n")))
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
        let web_config = ureq::Agent::config_builder()
            .timeout_global(Some(WEB_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .build();
        let web = ureq::Agent::with_parts(
            web_config,
            ureq::unversioned::transport::DefaultConnector::default(),
            PublicIpResolver,
        );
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
        recall_text(items.iter().map(|item| &item.facts))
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
        if !url.starts_with("http://") || !has_valid_public_http_authority(url) {
            // No TLS in this body, and host-side reads must never reach loopback,
            // RFC1918/mesh, link-local, or cloud metadata endpoints. Actual DNS
            // resolution and IP validation happen once inside `PublicIpResolver`
            // (zero DNS-rebinding TOCTOU).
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

#[derive(Debug, Default)]
struct PublicIpResolver;

impl ureq::unversioned::resolver::Resolver for PublicIpResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().ok_or(ureq::Error::HostNotFound)?;
        let bare_host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        if !is_allowed_public_host(bare_host) {
            return Err(ureq::Error::HostNotFound);
        }
        let addrs = ureq::unversioned::resolver::DefaultResolver::default().resolve(uri, config, timeout)?;
        if addrs.is_empty() || addrs.iter().any(|addr| !is_public_ip(addr.ip())) {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(addrs)
    }
}

fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || a == 0
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240)
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ip(std::net::IpAddr::V4(mapped));
            }
            let segs = v6.segments();
            // Reject IPv4-compatible (::/96), IPv4-translated (::ffff:0:0/96),
            // NAT64 well-known (64:ff9b::/96) and local-use (64:ff9b:1::/48),
            // 6to4 (2002::/16), Teredo (2001::/32), benchmarking (2001:2::/48),
            // ORCHIDv2 (2001:20::/28), documentation (2001:db8::/32),
            // discard-only (100::/64), ULA (fc00::/7), link-local (fe80::/10),
            // site-local (fec0::/10), loopback, unspecified, and multicast.
            let is_ipv4_compatible = segs[0..6] == [0; 6];
            let is_ipv4_translated = segs[0..4] == [0; 4] && segs[4] == 0xffff && segs[5] == 0;
            let is_nat64_wk = segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6] == [0; 4];
            let is_nat64_local = segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001;
            let is_6to4 = segs[0] == 0x2002;
            let is_teredo = segs[0] == 0x2001 && segs[1] == 0x0000;
            let is_benchmark = segs[0] == 0x2001 && segs[1] == 0x0002 && segs[2] == 0x0000;
            let is_orchid = segs[0] == 0x2001 && (segs[1] & 0xfff0) == 0x0020;
            let is_documentation = segs[0] == 0x2001 && segs[1] == 0x0db8;
            let is_discard = segs[0] == 0x0100 && segs[1..4] == [0; 3];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_ipv4_compatible
                || is_ipv4_translated
                || is_nat64_wk
                || is_nat64_local
                || is_6to4
                || is_teredo
                || is_benchmark
                || is_orchid
                || is_documentation
                || is_discard
                || (segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80
                || (segs[0] & 0xffc0) == 0xfec0)
        }
    }
}

fn is_allowed_public_host(host: &str) -> bool {
    if host.is_empty() || host.ends_with("..") {
        return false;
    }
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty()
        || normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
        || normalized.ends_with(".home.arpa")
    {
        return false;
    }
    if let Ok(ip) = normalized.parse::<std::net::IpAddr>() {
        return is_public_ip(ip);
    }
    true
}

fn has_valid_public_http_authority(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') || authority.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return false;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((h, tail)) = after_open.split_once(']') else { return false };
        let port = if tail.is_empty() {
            80u16
        } else if let Some(p) = tail.strip_prefix(':') {
            let Ok(p) = p.parse::<u16>() else { return false };
            p
        } else {
            return false;
        };
        (h, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return false;
        }
        let Ok(port) = p.parse::<u16>() else { return false };
        (h, port)
    } else {
        (authority, 80u16)
    };
    if host.is_empty() || port == 0 {
        return false;
    }
    is_allowed_public_host(host)
}

/// The line that ends a read whose result is titles and nothing of what they head (map 16.35, R19): she reads it with the
/// list, so she does not describe the contents of what she only saw named.
pub(crate) const TITLES_ONLY: &str = "Only titles were returned here; the contents were not read.";

/// What a campaign read shows, live and in the simulator alike (map 16.25.8): each ruling, newest first, at most
/// `RULINGS_SHOWN`, as `- {title}: {ruling}`, or `- {title} (title only: ...)` when no ruling text is held. None is not found.
pub(crate) fn rulings_text<'a>(rulings: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Result<String, ReadFailure> {
    let shown: Vec<String> = rulings.into_iter().take(RULINGS_SHOWN as usize).map(|(title, ruling)| ruling.map_or_else(|| format!("- {title} (title only: the ruling was not read)"), |ruling| format!("- {title}: {ruling}"))).collect();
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

fn is_valid_forge_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn encode_raw_path(path: &str) -> Option<String> {
    if path.is_empty() || path.contains(['?', '#', '%', '\\']) || path.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let mut encoded = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return None;
        }
        let escaped: String = segment
            .bytes()
            .map(|byte| {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                    (byte as char).to_string()
                } else {
                    format!("%{byte:02X}")
                }
            })
            .collect();
        encoded.push(escaped);
    }
    Some(encoded.join("/"))
}

/// A repo read from the forge: a repo is its description and its recent pull requests, merged and closed only, so an open
/// one is never listed by title (map 16.22.2); a pull request by number, a commit's message, or a file.
pub(crate) fn repo_read(forge: &dyn ForgeGet, target: &str) -> Result<String, ReadFailure> {
    let rest = target.strip_prefix("GameCult/").ok_or(ReadFailure::NotFound)?;
    if let Some((name, words)) = rest.split_once("?q=") {
        if !is_valid_forge_segment(name) {
            return Err(ReadFailure::NotFound);
        }
        return search(forge, name, words.trim());
    }
    let end = rest.find(['/', '#', '@']).unwrap_or(rest.len());
    let (name, suffix) = rest.split_at(end);
    if !is_valid_forge_segment(name) {
        return Err(ReadFailure::NotFound);
    }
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
{}
{TITLES_ONLY}", repo["description"].as_str().unwrap_or_default(), listed.join("
")))
        }
        Some('#') => {
            let pull_num = &suffix[1..];
            if pull_num.is_empty() || !pull_num.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ReadFailure::NotFound);
            }
            let pull = forge_json(forge, &format!("{base}/pulls/{pull_num}"))?;
            Ok(format!("#{} {} (opened by {}, {})

{}", pull["number"], pull["title"].as_str().unwrap_or_default(), pull["user"]["login"].as_str().unwrap_or("?"), if pull["merged"].as_bool() == Some(true) { "merged" } else { pull["state"].as_str().unwrap_or("?") }, pull["body"].as_str().unwrap_or_default()))
        }
        Some('@') => {
            let rev = &suffix[1..];
            if !is_valid_forge_segment(rev) {
                return Err(ReadFailure::NotFound);
            }
            let commit = forge_json(forge, &format!("{base}/git/commits/{rev}"))?;
            commit["commit"]["message"].as_str().map(str::to_owned).ok_or(ReadFailure::Failed)
        }
        _ => {
            let raw = encode_raw_path(&suffix[1..]).ok_or(ReadFailure::NotFound)?;
            forge_text(forge, &format!("{base}/raw/{raw}"))
        }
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
    if listed.is_empty() { Err(ReadFailure::NotFound) } else { Ok(format!("{}\n{TITLES_ONLY}", listed.join("\n"))) }
}

/// What a mind recall shows, live and under test: each document's words as a list, then the titles-only line. None is not found.
fn recall_text<'a>(facts: impl IntoIterator<Item = &'a PipelineFacts>) -> Result<String, ReadFailure> {
    let listed: Vec<String> = facts.into_iter().map(|facts| format!("- {}", facts_words(facts))).collect();
    if listed.is_empty() { Err(ReadFailure::NotFound) } else { Ok(format!("{}\n{TITLES_ONLY}", listed.join("\n"))) }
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
