//! Her domain (map 16.22.2, as 16.22.8 amends it): what moved in her part of the coop since her last wake, read by code
//! each wake with no model call, and the lines Select renders under `In {her} domain lately:`.
//!
//! Sources:
//! - Her repos are her in-force stewardship records, read through her own read door. A campaign's `repos` list is never
//!   read: it does not own what she stewards, and K23a found it disagreeing with the records that do.
//! - Campaigns enter only through their own documents held in her own mind: rulings admitted, follow-ups opened and
//!   closed, cut reports and verdicts. A campaign in another Mind's mind is not in hers, whatever repo it names.
//! - The forge gives each stewarded repo's pull requests: title, opening account, when opened and when merged. A commit
//!   is never read: every agent commit is the operator's account, so its author says nothing about who worked.
//!
//! Past tense only, and meaning over counts: merged and ruled titles are shown, because they happened, at most two a line
//! and the rest counted. What is still open (a pull request, a follow-up) is a count, never a title, so the section is
//! never a task queue. Cut reports and verdicts are never counted: a digest of the pipeline's machinery is the status
//! talk the Persona-only turn removed. "Who" is people and Minds, never a faculty: a pull request's opener, and for an
//! admission the Mind or person that ran it, read from its provenance (`Who`); when that cannot be told, no one is named.
//!
//! A stewarded repo that is archived, that the forge does not find, or that it answers with a redirect is skipped and
//! reported, never shown to her. Any other failed read fails the whole read: `project` leaves the section out and its
//! report says why. It never renders "nothing moved", which would be false.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, Utc};
use cultnet_rs::Selection;
use eureka_pipeline::PipelineKind;
use eureka_state::HuginnClient;
use eureka_state::hold::Ask;
use huginn_mind::{Faculty, HuginnMindRequest, HuginnMindResponse, PipelineDocumentSummary, PipelineFacts, PipelinePageItems, PipelineProvenance, PipelineSelectionPage};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::select::{People, capitalized, clip, spoken};
use crate::queue::{any_of, in_force, of_kind};

/// The most lines the section shows, a counted line included (map 16.22.2).
pub(crate) const DOMAIN_LINES: usize = 6;
/// A merged or ruled title is clipped to this, with a mark where it was cut.
const TITLE_BYTES: usize = 120;
/// The most titles one line quotes; the rest of its titles are counted.
const TITLES_PER_LINE: usize = 2;
/// The window: since her last wake, at least a day and at most a week.
const WINDOW_MIN_HOURS: i64 = 24;
const WINDOW_MAX_DAYS: i64 = 7;
/// One page of the forge's pull requests, and how many pages of one repo a read takes: 200 moved in a week is past
/// anything the coop has seen, and a repo past it fails the read rather than show part of it.
const PULLS_PAGE: usize = 50;
const PULLS_PAGES: usize = 4;
/// The page the mind's event read asks for.
const EVENTS_PAGE: u32 = 200;
/// The whole of one forge call.
const FORGE_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the window opens: her last wake, held to at least a day and at most a week before `now`; a week when she has
/// not woken before.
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

/// A pull request as the forge lists it: its title, the account that opened it, when, and when it merged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pull {
    pub(crate) title: String,
    pub(crate) opener: String,
    pub(crate) opened_at: DateTime<Utc>,
    #[serde(default)]
    pub(crate) merged_at: Option<DateTime<Utc>>,
    /// Still open on the forge.
    #[serde(default)]
    pub(crate) open: bool,
}

/// A campaign held in her mind, what was admitted under it in the window, and how many of its follow-ups stand open now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CampaignFacts {
    pub(crate) slug: String,
    #[serde(default)]
    pub(crate) events: Vec<Admitted>,
    /// Its follow-ups in force now: told as "N things still open", never by name.
    #[serde(default)]
    pub(crate) open: usize,
}

/// One admission under a campaign: what it was, when, a ruling's title, and who ran it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Admitted {
    pub(crate) what: Moved,
    pub(crate) at: DateTime<Utc>,
    /// A ruling's title; nothing else carries one here, so no open item's words can reach her.
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) who: Who,
}

/// What an admission was. `Worked` is a cut report or a verdict: it says who worked on the campaign and is never counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Moved {
    Ruled,
    FollowUpOpened,
    FollowUpClosed,
    Worked,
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

impl DomainSource for MindDomain {
    fn read(&self, since: DateTime<Utc>, now: DateTime<Utc>) -> Result<DomainFacts> {
        let ask = |selection: &Selection| -> Result<PipelineSelectionPage> {
            let request = HuginnMindRequest::Query { instance: self.client.instance().clone(), selection: selection.clone(), semantic: None };
            match self.client.call(request).map_err(|_| anyhow!("her mind could not be asked"))? {
                HuginnMindResponse::Query(page) => Ok(page),
                HuginnMindResponse::Refused(_) => bail!("her mind refused the read"),
                _ => bail!("her mind answered a read with something else"),
            }
        };
        read(&ask, &self.client.instance().0, &self.forge, since, now)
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
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(FORGE_TIMEOUT)).http_status_as_error(false).max_redirects(0).max_redirects_will_error(false).build().into();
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

/// Her domain from `since`: her in-force stewardships and her campaigns through `ask` (her door), each stewarded repo's
/// pull requests through `forge`. Any failure fails the whole read, except a repo that is archived, missing or moved,
/// which is skipped and named.
pub(crate) fn read(ask: &Ask, her: &str, forge: &dyn ForgeGet, since: DateTime<Utc>, now: DateTime<Utc>) -> Result<DomainFacts> {
    let mut repos: Vec<String> = Vec::new();
    for item in all(ask, &in_force(of_kind(PipelineKind::Stewardship)))? {
        if let PipelineFacts::Stewardship { instance, repo, .. } = &item.facts
            && instance.0 == her
            && !repos.iter().any(|held| held.eq_ignore_ascii_case(&repo.0))
        {
            repos.push(repo.0.clone());
        }
    }
    let slugs: Vec<String> = all(ask, &in_force(of_kind(PipelineKind::Campaign)))?.iter().map(|item| root(item).to_owned()).collect::<BTreeSet<_>>().into_iter().collect();
    let mut campaigns: Vec<CampaignFacts> = slugs.iter().map(|slug| CampaignFacts { slug: slug.clone(), events: Vec::new(), open: 0 }).collect();
    if !slugs.is_empty() {
        let kinds = [PipelineKind::Ruling, PipelineKind::FollowUp, PipelineKind::CutReport, PipelineKind::Verdict, PipelineKind::Resolution];
        let selection = Selection { schemas: Some(kinds.iter().map(|kind| kind.type_id().to_owned()).collect()), ..Selection::default() };
        let roots: Vec<&str> = slugs.iter().map(String::as_str).collect();
        for item in all(ask, &any_of(in_force(of_kind(PipelineKind::FollowUp)), "root", &roots))? {
            if let Some(campaign) = campaigns.iter_mut().find(|campaign| campaign.slug == root(&item)) {
                campaign.open += 1;
            }
        }
        for item in newest(ask, &any_of(selection, "root", &roots), since)? {
            let what = match &item.facts {
                PipelineFacts::Ruling { .. } => Moved::Ruled,
                PipelineFacts::FollowUp { .. } => Moved::FollowUpOpened,
                PipelineFacts::CutReport { .. } | PipelineFacts::Verdict { .. } => Moved::Worked,
                PipelineFacts::Resolution { subject, .. } if subject.kind == PipelineKind::FollowUp => Moved::FollowUpClosed,
                _ => continue,
            };
            let title = match &item.facts {
                PipelineFacts::Ruling { title, .. } => Some(title.0.clone()),
                _ => None,
            };
            let at = admitted_at(&item)?;
            if let Some(campaign) = campaigns.iter_mut().find(|campaign| campaign.slug == root(&item)) {
                campaign.events.push(Admitted { what, at, title, who: who(&item.admission.provenance, her) });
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
            let opened_at = instant(&pull["created_at"]).with_context(|| format!("a pull request of {repo} has no opening time"))?;
            let merged_at = if pull["merged"].as_bool() == Some(true) { instant(&pull["merged_at"]) } else { None };
            found.push(Pull { title: title.to_owned(), opener: opener.to_owned(), opened_at, merged_at: merged_at.filter(|at| *at <= now), open: pull["state"].as_str() == Some("open") });
        }
        if listed.len() < PULLS_PAGE {
            return Ok(found);
        }
    }
    bail!("more than {} pull requests of {repo} moved in the window", PULLS_PAGE * PULLS_PAGES)
}

// ---------------------------------------------------------------------------------------------
// The lines.

/// "since Tuesday": the window's opening in words, from where `now` stands.
fn since_words(since: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let days = (now.date_naive() - since.date_naive()).num_days();
    match days {
        ..=1 => "since yesterday".to_owned(),
        2..=6 => format!("since {}", since.format("%A")),
        _ => format!("since last {}", since.format("%A")),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Names joined as a sentence says them: "a", "a and b", "a, b and c".
fn joined(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// At most `TITLES_PER_LINE` titles, each clipped and quoted, and the rest counted.
fn titles(all: &[&str]) -> String {
    let mut shown: Vec<String> = all.iter().take(TITLES_PER_LINE).map(|title| spoken(&clip(title, TITLE_BYTES))).collect();
    if all.len() > TITLES_PER_LINE {
        shown.push(format!("{} more", all.len() - TITLES_PER_LINE));
    }
    joined(&shown)
}

fn within(at: DateTime<Utc>, since: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    since <= at && at <= now
}

/// Who worked on a campaign, in words, from who ran what moved: "Meta and Nibu" where the operator drove, "Nibu's own
/// sessions" where only hers ran, "Meta" alone; none when no one can be told.
fn workers(events: &[&Admitted], names: &Names) -> Option<String> {
    let has = |who: Who| events.iter().any(|event| event.who == who);
    let operator = has(Who::Operator) || has(Who::OperatorWithHer);
    let her = has(Who::Her) || has(Who::OperatorWithHer);
    match (operator, her) {
        (true, true) => Some(format!("{} and {}", names.operator, names.her)),
        (true, false) => Some(names.operator.clone()),
        (false, true) => Some(format!("{}'s own sessions", names.her)),
        (false, false) => None,
    }
}

/// One line per stewarded repo and per campaign that moved from `since` to `now`, newest activity first, each in code's
/// words: merged and ruled titles, at most two and the rest counted, and what still stands open as a count. A repo or
/// campaign where nothing moved, or where nothing moved that can be told (no title and no one to name), has no line.
pub(crate) fn lines(facts: &DomainFacts, since: DateTime<Utc>, now: DateTime<Utc>, names: &Names) -> Vec<String> {
    let when = since_words(since, now);
    let mut dated: Vec<(DateTime<Utc>, String)> = Vec::new();
    for repo in &facts.repos {
        let merged: Vec<&Pull> = repo.pulls.iter().filter(|pull| pull.merged_at.is_some_and(|at| within(at, since, now))).collect();
        let opened = repo.pulls.iter().filter(|pull| pull.open && within(pull.opened_at, since, now)).count();
        let latest = merged.iter().filter_map(|pull| pull.merged_at).chain(repo.pulls.iter().filter(|pull| pull.open && within(pull.opened_at, since, now)).map(|pull| pull.opened_at)).max();
        let Some(latest) = latest else { continue };
        let mut parts = Vec::new();
        if !merged.is_empty() {
            let openers: Vec<String> = merged.iter().map(|pull| pull.opener.clone()).collect::<BTreeSet<_>>().into_iter().collect();
            let named: Vec<&str> = merged.iter().map(|pull| pull.title.as_str()).collect();
            parts.push(format!("{} merged {when} ({}), opened by {}", plural(merged.len(), "pull request", "pull requests"), titles(&named), joined(&openers)));
        }
        if opened > 0 {
            parts.push(format!("{} opened {when} and not merged yet", plural(opened, "pull request", "pull requests")));
        }
        dated.push((latest, format!("- {}: {}.", repo.repo, parts.join("; "))));
    }
    for campaign in &facts.campaigns {
        let events: Vec<&Admitted> = campaign.events.iter().filter(|event| within(event.at, since, now)).collect();
        let Some(latest) = events.iter().map(|event| event.at).max() else { continue };
        let ruled: Vec<&str> = events.iter().filter(|event| event.what == Moved::Ruled).filter_map(|event| event.title.as_deref()).collect();
        let mut parts = Vec::new();
        match (workers(&events, names), ruled.is_empty()) {
            (Some(who), true) => parts.push(format!("{who} worked on it {when}")),
            (Some(who), false) => parts.push(format!("{who} worked on it {when}; ruled {}", titles(&ruled))),
            (None, false) => parts.push(format!("ruled {when} {}", titles(&ruled))),
            (None, true) => continue,
        }
        if campaign.open > 0 {
            parts.push(plural(campaign.open, "thing still open", "things still open"));
        }
        dated.push((latest, format!("- {}: {}.", campaign.slug, parts.join("; "))));
    }
    // Newest activity first; a tie keeps the order read.
    dated.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    dated.into_iter().map(|(_, line)| line).collect()
}

#[cfg(test)]
mod tests;
