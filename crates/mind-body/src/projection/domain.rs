//! Her domain (map 16.22.2, as 16.22.8 amends it): what moved in her part of the coop since her last wake, read by code
//! each wake with no model call, and the lines Select renders under `In {her} domain lately:`.
//!
//! Sources:
//! - Her repos are her in-force stewardship records, read through her own read door. A campaign's `repos` list is never
//!   read: it does not own what she stewards, and K23a found it disagreeing with the records that do.
//! - Campaigns enter only through their own documents held in her own mind: the rulings admitted under them. A campaign in
//!   another Mind's mind is not in hers, whatever repo it names.
//! - The forge gives each stewarded repo's merged pull requests: title, opening account, when merged. A commit is never
//!   read: every agent commit is the operator's account, so its author says nothing about who worked.
//!
//! Everything, in full, in a stated window (the operator: "Either show the full commit log or don't show it at all,
//! telling it a bunch of stuff moved without saying what is anti-signal"). The digest is one item per ruling admitted and
//! per pull request merged in the window, each with its whole title and who: people and Minds, never a faculty (`Who`).
//! It carries no count and no "and N more": nothing open, no follow-up, no cut report or verdict. Completeness comes from
//! the window, not from the item count: when the whole window does not fit the section's guard, Select shrinks the window
//! from its old end (`select::domain_lines`), never drops an item inside it, and states the window it shows.
//!
//! A stewarded repo that is archived, that the forge does not find, or that it answers with a redirect is skipped and
//! reported, never shown to her. Any other failed read fails the whole read: `project` leaves the section out and its
//! report says why. It never renders "nothing moved", which would be false.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, DurationRound, Utc};
use cultnet_rs::Selection;
use eureka_pipeline::PipelineKind;
use eureka_state::HuginnClient;
use eureka_state::hold::Ask;
use huginn_mind::{Faculty, HuginnMindRequest, HuginnMindResponse, PipelineDocumentSummary, PipelineFacts, PipelinePageItems, PipelineProvenance, PipelineSelectionPage};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::select::{People, capitalized, spoken};
use crate::queue::{any_of, in_force, of_kind};

/// The window when she has not woken before, and the furthest back it ever reaches.
const WINDOW_MAX_DAYS: i64 = 7;
/// The least the window reaches back (map 16.22.2): a day, however recently she woke.
const WINDOW_MIN_HOURS: i64 = 24;
/// One page of the forge's pull requests, and how many pages of one repo a read takes: 200 moved in a week is past
/// anything the coop has seen, and a repo past it fails the read rather than show part of it.
const PULLS_PAGE: usize = 50;
const PULLS_PAGES: usize = 4;
/// The page the mind's ruling read asks for.
const EVENTS_PAGE: u32 = 200;
/// The whole of one forge call.
const FORGE_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the window opens: her last wake, but at least a day and at most a week before `now`; a week when she has not
/// woken before.
pub(crate) fn since(last_wake: Option<DateTime<Utc>>, now: DateTime<Utc>) -> DateTime<Utc> {
    let earliest = now - chrono::Duration::days(WINDOW_MAX_DAYS);
    let latest = now - chrono::Duration::hours(WINDOW_MIN_HOURS);
    last_wake.map_or(earliest, |at| at.clamp(earliest, latest))
}

/// What moved in her domain, as read: the facts the section is rendered from. A harness fixture carries the same
/// (`[domain]` in a room fixture, `[cast.domain]` in a simulation plan), so a re-test reads no forge and no mind.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainFacts {
    #[serde(default)]
    pub(crate) repos: Vec<RepoFacts>,
    #[serde(default)]
    pub(crate) campaigns: Vec<CampaignFacts>,
    /// Stewarded repos the read skipped, and why: reported, never shown to her.
    #[serde(default)]
    pub(crate) skipped: Vec<Skipped>,
}

/// One stewarded repo and its pull requests that moved in the window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepoFacts {
    /// `Org/Repo`.
    pub(crate) repo: String,
    #[serde(default)]
    pub(crate) pulls: Vec<Pull>,
}

/// A pull request as the forge lists it: its title, the account that opened it, and when it merged (none when it has not).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pull {
    pub(crate) title: String,
    pub(crate) opener: String,
    #[serde(default)]
    pub(crate) merged_at: Option<DateTime<Utc>>,
}

/// A campaign held in her mind and the rulings admitted under it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CampaignFacts {
    pub(crate) slug: String,
    #[serde(default)]
    pub(crate) rulings: Vec<Ruled>,
}

/// A ruling admitted: when, its whole title, and who ran the admission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ruled {
    pub(crate) at: DateTime<Utc>,
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) who: Who,
    /// The ruling's own words, when the record holds them: what a campaign read shows after the title (map 16.25.8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ruling: Option<String>,
}

/// Who ran an admission, as people and Minds: her own organs (her Persona turn, her Self runs and what they dispatch),
/// the operator driving a session on her behalf, or the operator; never a faculty. `Unknown` names no one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Who {
    #[default]
    Unknown,
    Her,
    OperatorWithHer,
    Operator,
}

/// The names a line calls people by: hers, and the operator's as her state holds the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Names {
    pub(crate) her: String,
    pub(crate) operator: String,
}

impl Names {
    /// Her public name (her instance, capitalized, when the state has none), and the operator by the label of her live
    /// bond with the operator ("the operator" when she holds none).
    pub(crate) fn of(state: &Value, people: &People, instance: &str) -> Self {
        let her = state["publicName"].as_str().map(str::trim).filter(|name| !name.is_empty()).map_or_else(|| capitalized(instance), str::to_owned);
        let operator = state["affect"]["socialBonds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|bond| !matches!(bond["status"].as_str(), Some("retired" | "cooled" | "resolved")))
            .find(|bond| bond["object"]["id"].as_str().is_some_and(|id| people.person_of(id) == "operator"))
            .and_then(|bond| bond["object"]["label"].as_str().map(str::trim).filter(|label| !label.is_empty()).map(str::to_owned))
            .unwrap_or_else(|| "the operator".to_owned());
        Self { her, operator }
    }
}

/// A stewarded repo the read skipped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Skipped {
    pub(crate) repo: String,
    pub(crate) why: Skip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Skip {
    Archived,
    NotFound,
    Moved,
}

/// What `project` reads her domain through: read-only by type. The live one is `MindDomain`; a fixture's facts are their
/// own source.
pub trait DomainSource {
    /// What moved in her domain from `since` to `now`.
    fn read(&self, since: DateTime<Utc>, now: DateTime<Utc>) -> Result<DomainFacts>;
    /// The repos she stewards in force (`Org/Repo`): the drain's input to `heartbeat::own_rooms`. A source with no mind behind it names none.
    fn stewarded(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

impl DomainSource for DomainFacts {
    fn read(&self, _since: DateTime<Utc>, _now: DateTime<Utc>) -> Result<DomainFacts> {
        Ok(self.clone())
    }
}

/// Her domain, live: her mind through her own read door (a query and nothing else is ever sent), and the forge.
pub struct MindDomain {
    client: HuginnClient,
    forge: HttpForge,
}

impl MindDomain {
    pub fn new(client: HuginnClient, forge: HttpForge) -> Self {
        Self { client, forge }
    }
}

impl MindDomain {
    fn ask(&self, selection: &Selection) -> Result<PipelineSelectionPage> {
        let request = HuginnMindRequest::Query { instance: self.client.instance().clone(), selection: selection.clone(), semantic: None };
        match self.client.call(request).map_err(|_| anyhow!("her mind could not be asked"))? {
            HuginnMindResponse::Query(page) => Ok(page),
            HuginnMindResponse::Refused(_) => bail!("her mind refused the read"),
            _ => bail!("her mind answered a read with something else"),
        }
    }
}

impl DomainSource for MindDomain {
    fn read(&self, since: DateTime<Utc>, now: DateTime<Utc>) -> Result<DomainFacts> {
        read(&|selection| self.ask(selection), &self.client.instance().0, &self.forge, since, now)
    }

    fn stewarded(&self) -> Result<Vec<String>> {
        stewarded(&|selection| self.ask(selection), &self.client.instance().0)
    }
}

/// One GET on the forge: the status and the body.
pub(crate) trait ForgeGet {
    fn get(&self, path: &str) -> Result<(u16, String)>;
}

/// The forge's public API over HTTP, anonymous: what anyone may read. No redirect is followed: a redirect names a moved
/// repo, which is skipped.
pub struct HttpForge {
    agent: ureq::Agent,
    base: String,
}

impl HttpForge {
    /// `base_url` is the forge's root, the one `/api/v1` hangs from.
    pub fn new(base_url: &str) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(FORGE_TIMEOUT)).http_status_as_error(false).max_redirects(0).max_redirects_will_error(false).proxy(None).build().into();
        Self { agent, base: base_url.trim_end_matches('/').to_owned() }
    }
}

impl ForgeGet for HttpForge {
    fn get(&self, path: &str) -> Result<(u16, String)> {
        // An error names no address: the forge's answer is the report's to know about, its address is not.
        let mut response = self.agent.get(format!("{}{path}", self.base)).call().map_err(|_| anyhow!("the forge did not answer"))?;
        let status = response.status().as_u16();
        let body = response.body_mut().read_to_string().map_err(|_| anyhow!("the forge's answer was cut off"))?;
        Ok((status, body))
    }
}

/// Every header of a selection, newest admission first, down to the first admitted before `since`.
fn newest(ask: &Ask, selection: &Selection, since: DateTime<Utc>) -> Result<Vec<PipelineDocumentSummary>> {
    let mut asking = Selection { descending: true, limit: Some(EVENTS_PAGE), ..selection.clone() };
    let mut found = Vec::new();
    loop {
        let page = ask(&asking)?;
        let PipelinePageItems::Headers(items) = page.items else { bail!("her mind answered documents to a header read") };
        for item in items {
            if admitted_at(&item)? < since {
                return Ok(found);
            }
            found.push(item);
        }
        match page.next {
            Some(cursor) => asking.cursor = Some(cursor),
            None => return Ok(found),
        }
    }
}

/// Every header of a selection, in the mind's order.
fn all(ask: &Ask, selection: &Selection) -> Result<Vec<PipelineDocumentSummary>> {
    eureka_state::hold::headers(ask, selection)
}

fn admitted_at(item: &PipelineDocumentSummary) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&item.admission.admitted_at).map(|at| at.with_timezone(&Utc)).map_err(|_| anyhow!("an admission time in her mind does not read"))
}

/// A key's root segment: the campaign a document belongs to, or the instance of a stewardship.
fn root(item: &PipelineDocumentSummary) -> &str {
    item.id.id.0.split(':').next().unwrap_or_default()
}

/// Who ran an admission in her mind, from its provenance, never its faculty: the operator's own admission; an agent of her
/// own organs (`mind-persona`, `mind-self-run` and the runs it dispatches: every `mind-` agent), which is her; an agent or
/// a session named for her (`nibu-hands`, `nibu-self-2026-11-17`: the per-Mind sessions the operator runs for her), which
/// is the operator with her. A replayed admission, and any other agent, names no one. Never a git author.
fn who(provenance: &PipelineProvenance, her: &str) -> Who {
    let (agent, session) = (provenance.agent.0.as_str(), provenance.session.0.as_str());
    let named = |text: &str| text.strip_prefix(her).is_some_and(|rest| rest.starts_with('-'));
    if provenance.imported_from.is_some() {
        Who::Unknown
    } else if provenance.faculty == Faculty::Operator {
        Who::Operator
    } else if agent.starts_with("mind-") {
        Who::Her
    } else if named(agent) || named(session) {
        Who::OperatorWithHer
    } else {
        Who::Unknown
    }
}

/// The repos `her` stewards in force, each once.
pub(crate) fn stewarded(ask: &Ask, her: &str) -> Result<Vec<String>> {
    let mut repos: Vec<String> = Vec::new();
    for item in all(ask, &in_force(of_kind(PipelineKind::Stewardship)))? {
        if let PipelineFacts::Stewardship { instance, repo, .. } = &item.facts
            && instance.0 == her
            && !repos.iter().any(|held| held.eq_ignore_ascii_case(&repo.0))
        {
            repos.push(repo.0.clone());
        }
    }
    Ok(repos)
}

/// Her domain from `since`: her in-force stewardships and her campaigns through `ask` (her door), each stewarded repo's
/// pull requests through `forge`. Any failure fails the whole read, except a repo that is archived, missing or moved,
/// which is skipped and named.
pub(crate) fn read(ask: &Ask, her: &str, forge: &dyn ForgeGet, since: DateTime<Utc>, now: DateTime<Utc>) -> Result<DomainFacts> {
    let repos = stewarded(ask, her)?;
    let slugs: Vec<String> = all(ask, &in_force(of_kind(PipelineKind::Campaign)))?.iter().map(|item| root(item).to_owned()).collect::<BTreeSet<_>>().into_iter().collect();
    let mut campaigns: Vec<CampaignFacts> = slugs.iter().map(|slug| CampaignFacts { slug: slug.clone(), rulings: Vec::new() }).collect();
    if !slugs.is_empty() {
        let roots: Vec<&str> = slugs.iter().map(String::as_str).collect();
        for item in newest(ask, &any_of(of_kind(PipelineKind::Ruling), "root", &roots), since)? {
            let PipelineFacts::Ruling { title, .. } = &item.facts else { continue };
            let at = admitted_at(&item)?;
            if let Some(campaign) = campaigns.iter_mut().find(|campaign| campaign.slug == root(&item)) {
                campaign.rulings.push(Ruled { at, title: title.0.clone(), who: who(&item.admission.provenance, her), ruling: None });
            }
        }
    }
    let mut facts = DomainFacts { repos: Vec::new(), campaigns, skipped: Vec::new() };
    for repo in repos {
        match repo_state(forge, &repo)? {
            Some(why) => facts.skipped.push(Skipped { repo, why }),
            None => {
                let pulls = pulls(forge, &repo, since, now)?;
                facts.repos.push(RepoFacts { repo, pulls });
            }
        }
    }
    Ok(facts)
}

/// Why a repo is skipped, or none when it is live: archived, not found (404), or moved (a redirect). Any other answer
/// fails the read.
fn repo_state(forge: &dyn ForgeGet, repo: &str) -> Result<Option<Skip>> {
    let (status, body) = forge.get(&format!("/api/v1/repos/{repo}"))?;
    match status {
        404 => Ok(Some(Skip::NotFound)),
        300..400 => Ok(Some(Skip::Moved)),
        200 => {
            let value: Value = serde_json::from_str(&body).map_err(|_| anyhow!("the forge's answer for {repo} is not JSON"))?;
            let archived = value["archived"].as_bool().with_context(|| format!("the forge did not say whether {repo} is archived"))?;
            Ok(archived.then_some(Skip::Archived))
        }
        status => bail!("the forge answered {status} for {repo}"),
    }
}

fn instant(value: &Value) -> Option<DateTime<Utc>> {
    value.as_str().and_then(|text| DateTime::parse_from_rfc3339(text).ok()).map(|at| at.with_timezone(&Utc))
}

/// The pull requests of `repo` updated since `since`, newest update first, as the forge lists them. A repo with more
/// than `PULLS_PAGES` pages of them in the window fails the read, never a silent part.
fn pulls(forge: &dyn ForgeGet, repo: &str, since: DateTime<Utc>, now: DateTime<Utc>) -> Result<Vec<Pull>> {
    let mut found = Vec::new();
    for page in 1..=PULLS_PAGES {
        let (status, body) = forge.get(&format!("/api/v1/repos/{repo}/pulls?state=all&sort=recentupdate&limit={PULLS_PAGE}&page={page}"))?;
        ensure!(status == 200, "the forge answered {status} to the pull requests of {repo}");
        let value: Value = serde_json::from_str(&body).map_err(|_| anyhow!("the forge's pull requests of {repo} are not JSON"))?;
        let listed = value.as_array().with_context(|| format!("the forge's pull requests of {repo} are not a list"))?;
        for pull in listed {
            let updated = instant(&pull["updated_at"]).with_context(|| format!("a pull request of {repo} has no update time"))?;
            if updated < since {
                return Ok(found);
            }
            let title = pull["title"].as_str().with_context(|| format!("a pull request of {repo} has no title"))?;
            let opener = pull["user"]["login"].as_str().with_context(|| format!("a pull request of {repo} has no opener"))?;
            let merged_at = if pull["merged"].as_bool() == Some(true) { instant(&pull["merged_at"]) } else { None };
            found.push(Pull { title: title.to_owned(), opener: opener.to_owned(), merged_at: merged_at.filter(|at| *at <= now) });
        }
        if listed.len() < PULLS_PAGE {
            return Ok(found);
        }
    }
    bail!("more than {} pull requests of {repo} moved in the window", PULLS_PAGE * PULLS_PAGES)
}

// ---------------------------------------------------------------------------------------------
// The items.

/// What a digest item is about: a stewarded repo or a campaign of hers, so a read can name it (16.22.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub(crate) enum About {
    Repo(String),
    Campaign(String),
}

/// One thing that happened in her domain, in code's words, whole: a ruling admitted or a pull request merged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Item {
    pub(crate) at: DateTime<Utc>,
    pub(crate) text: String,
    pub(crate) about: About,
}

/// `at` down to its whole minute: a window opens on a minute, so the minute it states holds everything after it.
pub(crate) fn floor_minute(at: DateTime<Utc>) -> DateTime<Utc> {
    at.duration_trunc(chrono::Duration::minutes(1)).unwrap_or(at)
}

/// What a read of her domain gave the packet: every item from `since` (a whole minute) to `now`, newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Digest {
    pub(crate) since: DateTime<Utc>,
    /// Her last wake: what came after it is new to her.
    pub(crate) last_look: Option<DateTime<Utc>>,
    pub(crate) now: DateTime<Utc>,
    pub(crate) items: Vec<Item>,
}

/// Who ran a ruling's admission, in words after "ruled": by her with the operator where the operator drove a session of
/// hers (her bond's label for the operator may carry a clause, "Meta, the operator", so it comes last), by the operator,
/// in her own session; nothing when no one can be told.
fn by(who: Who, names: &Names) -> String {
    match who {
        Who::OperatorWithHer => format!(" by {} with {}", names.her, names.operator),
        Who::Operator => format!(" by {}", names.operator),
        Who::Her => format!(" in {}'s own session", names.her),
        Who::Unknown => String::new(),
    }
}

/// Every ruling admitted and every pull request merged from `since` to `now`, one item each, newest first, each whole:
/// `- lodur: ruled by Meta and Nibu: "…"` and `- GameCult/AquaSynth: merged "…", opened by aqua`. Nothing is counted.
pub(crate) fn digest(facts: &DomainFacts, since: DateTime<Utc>, last_look: Option<DateTime<Utc>>, now: DateTime<Utc>, names: &Names) -> Digest {
    let since = floor_minute(since);
    let within = |at: DateTime<Utc>| since <= at && at <= now;
    let mut items: Vec<Item> = Vec::new();
    for repo in &facts.repos {
        for pull in &repo.pulls {
            if let Some(at) = pull.merged_at.filter(|at| within(*at)) {
                items.push(Item { at, text: format!("- {}: merged {}, opened by {}", repo.repo, spoken(pull.title.trim()), pull.opener), about: About::Repo(repo.repo.clone()) });
            }
        }
    }
    for campaign in &facts.campaigns {
        for ruled in campaign.rulings.iter().filter(|ruled| within(ruled.at)) {
            items.push(Item { at: ruled.at, text: format!("- {}: ruled{}: {}", campaign.slug, by(ruled.who, names), spoken(ruled.title.trim())), about: About::Campaign(campaign.slug.clone()) });
        }
    }
    // Newest first; a tie keeps the order read.
    items.sort_by_key(|item| std::cmp::Reverse(item.at));
    Digest { since, last_look, now, items }
}

#[cfg(test)]
mod tests;
