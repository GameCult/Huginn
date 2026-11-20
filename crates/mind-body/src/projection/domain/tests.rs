//! The domain digest's reads (map 16.22.2, 16.22.8): her stewardships and campaigns through a real mind over a temporary
//! directory, the forge through a scripted one that records every path it is asked. What the packet makes of the lines
//! is tested with the packet (`projection/tests.rs`, `k23_*`).

use std::cell::RefCell;
use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use eureka_pipeline::{Date, PipelineCampaign, PipelineDocument, PipelineKind, PipelineStewardship, Slug};
use huginn_mind::Faculty;
use serde_json::json;

use super::*;
use crate::queue::MindPort;
use crate::testkit::{INSTANCE, TestMind, at, close, follow_up, id, recorded, reference, ruling, spec, spec_ref};

/// A forge that answers from a script and records what it was asked. A repo it holds no script for is a 404.
#[derive(Default)]
struct Forge {
    repos: BTreeMap<String, (u16, Value)>,
    pulls: BTreeMap<String, Value>,
    asked: RefCell<Vec<String>>,
}

impl Forge {
    fn live(mut self, repo: &str, pulls: Value) -> Self {
        self.repos.insert(repo.to_owned(), (200, json!({ "full_name": repo, "archived": false })));
        self.pulls.insert(repo.to_owned(), pulls);
        self
    }

    fn answering(mut self, repo: &str, status: u16, body: Value) -> Self {
        self.repos.insert(repo.to_owned(), (status, body));
        self
    }

    fn asked_about(&self, repo: &str) -> bool {
        self.asked.borrow().iter().any(|path| path.contains(repo))
    }
}

impl ForgeGet for Forge {
    fn get(&self, path: &str) -> Result<(u16, String)> {
        self.asked.borrow_mut().push(path.to_owned());
        let route = path.split('?').next().unwrap_or_default().trim_start_matches("/api/v1/repos/");
        if let Some(repo) = route.strip_suffix("/pulls") {
            return Ok(self.pulls.get(repo).map_or((404, "{}".to_owned()), |pulls| (200, pulls.to_string())));
        }
        Ok(self.repos.get(route).map_or((404, "{}".to_owned()), |(status, body)| (*status, body.to_string())))
    }
}

/// A forge that answers nothing.
struct Down;

impl ForgeGet for Down {
    fn get(&self, _path: &str) -> Result<(u16, String)> {
        bail!("the forge did not answer")
    }
}

const HUGINN: &str = "GameCult/Huginn";

fn now() -> DateTime<Utc> {
    at(0) + Duration::hours(1)
}

/// Three days before `now`: a Tuesday.
fn since() -> DateTime<Utc> {
    now() - Duration::days(3)
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339()
}

/// A pull request as the forge lists it.
fn pull(title: &str, opener: &str, opened: DateTime<Utc>, merged: Option<DateTime<Utc>>) -> Value {
    json!({
        "title": title,
        "user": { "login": opener },
        "created_at": stamp(opened),
        "updated_at": stamp(merged.unwrap_or(opened)),
        "merged": merged.is_some(),
        "merged_at": merged.map(stamp),
        "state": if merged.is_some() { "closed" } else { "open" },
    })
}

fn names() -> Names {
    Names { her: "Eureka".into(), operator: "Meta".into() }
}

fn read_through(mind: &TestMind, forge: &dyn ForgeGet) -> Result<DomainFacts> {
    read(&|selection: &Selection| mind.query(selection), &mind.instance().0, forge, since(), now())
}

fn stewardship_of(instance: &str, repo: &str) -> PipelineDocument {
    PipelineDocument::Stewardship(PipelineStewardship { instance: Slug(instance.into()), repo: repo.into(), sequence: 1, assigned_on: Date("2026-10-09".into()), note: "assigned".into(), names: vec![] })
}

fn campaign_listing(slug: &str, repos: &[&str]) -> PipelineDocument {
    let PipelineDocument::Campaign(campaign) = crate::testkit::campaign_named(slug, "Another campaign") else { unreachable!() };
    PipelineDocument::Campaign(PipelineCampaign { repos: repos.iter().map(|repo| (*repo).into()).collect(), ..campaign })
}

fn ruled(label: &str, title: &str) -> PipelineDocument {
    let PipelineDocument::Ruling(mut document) = ruling(label, None) else { unreachable!() };
    document.title = title.into();
    PipelineDocument::Ruling(document)
}

/// A mind where an unnamed agent opened two follow-ups and closed one, and her own Self run's Soul ruled once, all inside
/// the window.
fn worked_on() -> TestMind {
    let mind = TestMind::seeded();
    mind.committed(vec![spec("x")]);
    let PipelineDocument::FollowUp(mut sealed) = follow_up("f1", &spec_ref("x")) else { unreachable!() };
    sealed.item = "SEALED-FOLLOW-UP-ITEM, still to do".into();
    mind.committed(vec![PipelineDocument::FollowUp(sealed), follow_up("f2", &spec_ref("x"))]);
    mind.committed(vec![close(reference(PipelineKind::FollowUp, &id("follow_up", "f2")), recorded())]);
    assert!(matches!(mind.put_by(Faculty::Soul, "mind-self-run", "run-1", vec![ruled("r1", "The digest shows what merged")]), huginn_mind::PipelineAdmissionOutcome::Committed { .. }));
    mind
}

#[test]
fn the_window_opens_at_her_last_wake_within_a_day_and_a_week() {
    let now = now();
    assert_eq!(super::since(None, now), now - Duration::days(7), "never woken: a week");
    assert_eq!(super::since(Some(now - Duration::days(30)), now), now - Duration::days(7));
    assert_eq!(super::since(Some(now - Duration::minutes(10)), now), now - Duration::hours(24));
    assert_eq!(super::since(Some(now - Duration::days(2)), now), now - Duration::days(2));
}

#[test]
fn k23_her_door_and_the_forge_render_merged_and_ruled_titles_and_counts_of_what_is_open() {
    let mind = worked_on();
    let forge = Forge::default().live(HUGINN, json!([
        pull("Persona: the domain digest", "kiko", now() - Duration::days(2), Some(now() - Duration::minutes(30))),
        pull("OPEN-PR-TITLE-SENTINEL", "nibu", now() - Duration::hours(3), None),
    ]));
    let facts = read_through(&mind, &forge).unwrap();
    let lines = lines(&facts, since(), now(), &names());
    assert_eq!(lines, vec![
        "- GameCult/Huginn: 1 pull request merged since Tuesday (\"Persona: the domain digest\"), opened by kiko; 1 pull request opened since Tuesday and not merged yet.".to_owned(),
        "- eureka-body: Eureka's own sessions worked on it since Tuesday; ruled \"The digest shows what merged\"; 1 thing still open.".to_owned(),
    ]);
    let all = lines.join("\n");
    assert!(!all.contains("SEALED-FOLLOW-UP-ITEM") && !all.contains("OPEN-PR-TITLE-SENTINEL"), "nothing open is shown by name: {all}");
    // "Who" is the pull request's opener; no commit is ever read, so a commit's author can say nothing.
    assert!(forge.asked.borrow().iter().all(|path| !path.contains("/commits") && !path.contains("/git/")), "{:?}", forge.asked.borrow());
}

#[test]
fn k23_only_her_in_force_stewardships_name_her_repos_never_a_campaign_list() {
    let mind = TestMind::seeded();
    // A campaign of hers that lists a repo she does not steward, and a stewarded repo no campaign lists.
    mind.committed(vec![campaign_listing("other-camp", &["GameCult/NotHers"]), stewardship_of(INSTANCE, "GameCult/Lonely")]);
    let forge = Forge::default()
        .live(HUGINN, json!([]))
        .live("GameCult/Lonely", json!([pull("Lonely: first light", "aqua", now() - Duration::days(1), Some(now() - Duration::hours(5)))]))
        .live("GameCult/NotHers", json!([pull("NOT-HERS-SENTINEL", "void", now() - Duration::days(1), Some(now() - Duration::hours(5)))]));
    let facts = read_through(&mind, &forge).unwrap();
    assert!(!forge.asked_about("NotHers"), "a campaign's repo list is never read: {:?}", forge.asked.borrow());
    let all = lines(&facts, since(), now(), &names()).join("\n");
    assert!(all.contains("- GameCult/Lonely: 1 pull request merged since Tuesday (\"Lonely: first light\"), opened by aqua.") && !all.contains("NOT-HERS"), "{all}");
}

#[test]
fn k23_a_stewardship_of_another_instance_held_in_her_mind_names_no_repo_of_hers() {
    let mind = TestMind::seeded();
    let outcome = mind.put(vec![stewardship_of("kiko", "GameCult/Ratatoskr")]);
    let forge = Forge::default().live(HUGINN, json!([])).live("GameCult/Ratatoskr", json!([]));
    read_through(&mind, &forge).unwrap();
    assert!(!forge.asked_about("Ratatoskr"), "only her own stewardships ({outcome:?}): {:?}", forge.asked.borrow());
}

#[test]
fn k23_a_campaign_held_in_another_minds_mind_never_appears_in_hers() {
    let hers = TestMind::without_campaigns();
    let theirs = TestMind::seeded_as("kiko");
    theirs.committed(vec![ruled("r1", "THEIR-RULING-SENTINEL")]);
    let forge = Forge::default().live(HUGINN, json!([]));
    let facts = read_through(&hers, &forge).unwrap();
    assert!(facts.campaigns.is_empty(), "{facts:?}");
    assert!(!lines(&facts, since(), now(), &names()).join("\n").contains("THEIR-RULING-SENTINEL"));
}

#[test]
fn k23_an_archived_or_missing_or_moved_repo_renders_nothing_and_is_reported() {
    let mind = TestMind::without_campaigns();
    mind.committed(vec![stewardship_of(INSTANCE, "GameCult/Gone"), stewardship_of(INSTANCE, "GameCult/Renamed")]);
    let forge = Forge::default().answering(HUGINN, 200, json!({ "archived": true })).answering("GameCult/Renamed", 301, json!({}));
    let facts = read_through(&mind, &forge).unwrap();
    assert_eq!(
        facts.skipped,
        vec![
            Skipped { repo: HUGINN.into(), why: Skip::Archived },
            Skipped { repo: "GameCult/Gone".into(), why: Skip::NotFound },
            Skipped { repo: "GameCult/Renamed".into(), why: Skip::Moved },
        ]
    );
    assert!(facts.repos.is_empty(), "a skipped repo's pull requests are not read: {facts:?}");
    assert!(!forge.asked.borrow().iter().any(|path| path.contains("/pulls")), "{:?}", forge.asked.borrow());
    assert!(lines(&facts, since(), now(), &names()).is_empty());
}

#[test]
fn k23_a_failed_read_fails_whole_and_project_leaves_the_section_out_and_reports_why() {
    let mind = worked_on();
    assert!(read_through(&mind, &Down).is_err(), "a forge that does not answer fails the read");
    let refusing = Forge::default().answering(HUGINN, 500, json!({}));
    assert!(read_through(&mind, &refusing).is_err(), "a 500 is not a missing repo");

    struct Live<'a>(&'a TestMind);
    impl DomainSource for Live<'_> {
        fn read(&self, since: DateTime<Utc>, now: DateTime<Utc>) -> Result<DomainFacts> {
            read(&|selection: &Selection| self.0.query(selection), &self.0.instance().0, &Down, since, now)
        }
    }
    let (lines, report) = crate::projection::read_domain(Some(&Live(&mind)), None, now(), &names());
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!((report["read"].clone(), report["why"].as_str().is_some_and(|why| why.contains("forge"))), (json!(false), true), "{report}");
    let (lines, report) = crate::projection::read_domain(None, None, now(), &names());
    assert!(lines.is_empty() && report["read"] == json!(false), "{report}");
}

#[test]
fn k23_what_moved_before_the_window_is_not_shown() {
    let facts = DomainFacts {
        repos: vec![RepoFacts { repo: HUGINN.into(), pulls: vec![Pull { title: "Old".into(), opener: "kiko".into(), opened_at: since() - Duration::days(3), merged_at: Some(since() - Duration::hours(1)), open: false }] }],
        campaigns: vec![CampaignFacts { slug: "eureka-body".into(), events: vec![Admitted { what: Moved::Ruled, at: since() - Duration::hours(1), title: Some("Old".into()), who: Who::Her }], open: 0 }],
        skipped: vec![],
    };
    assert!(lines(&facts, since(), now(), &names()).is_empty());
}

#[test]
fn k23_lines_run_newest_first_and_clip_long_titles_and_count_past_two() {
    let long = "x".repeat(300);
    let merged = |hours: i64, title: &str| Pull { title: title.into(), opener: "kiko".into(), opened_at: now() - Duration::days(2), merged_at: Some(now() - Duration::hours(hours)), open: false };
    let facts = DomainFacts {
        repos: vec![
            RepoFacts { repo: "GameCult/Older".into(), pulls: vec![merged(30, "a")] },
            RepoFacts { repo: "GameCult/Newer".into(), pulls: vec![merged(1, &long), merged(2, "b"), merged(3, "c"), merged(4, "d")] },
        ],
        ..DomainFacts::default()
    };
    let lines = lines(&facts, since(), now(), &names());
    assert!(lines[0].starts_with("- GameCult/Newer: 4 pull requests merged since Tuesday (") && lines[1].starts_with("- GameCult/Older"), "{lines:?}");
    let clipped = format!("{}…", "x".repeat(TITLE_BYTES - '…'.len_utf8()));
    assert!(lines[0].contains(&format!("\"{clipped}\", \"b\" and 2 more), opened by kiko.")), "{}", lines[0]);
}

#[test]
fn a_fixture_reads_as_the_live_facts_do() {
    let facts: DomainFacts = toml::from_str(
        r#"
        [[repos]]
        repo = "GameCult/Aetheria"
        [[repos.pulls]]
        title = "Docs: passages made true"
        opener = "nibu"
        opened_at = "2026-10-08T10:00:00Z"
        merged_at = "2026-10-09T09:00:00Z"
        [[campaigns]]
        slug = "aetheria-release"
        [[campaigns.events]]
        what = "ruled"
        at = "2026-10-09T08:00:00Z"
        title = "Ship v0.2.0"
        who = "operator_with_her"
        [[skipped]]
        repo = "GameCult/Aetheria-legacy"
        why = "archived"
        "#,
    )
    .unwrap();
    assert_eq!(DomainSource::read(&facts, since(), now()).unwrap(), facts);
    assert_eq!(lines(&facts, since(), now(), &names()), vec![
        "- GameCult/Aetheria: 1 pull request merged since Tuesday (\"Docs: passages made true\"), opened by nibu.".to_owned(),
        "- aetheria-release: Meta and Eureka worked on it since Tuesday; ruled \"Ship v0.2.0\".".to_owned(),
    ]);
    assert!(toml::from_str::<DomainFacts>("[[repos]]\nrepo = \"x\"\nwho = \"y\"\n").is_err(), "an unknown key refuses the fixture");
}

/// Who is people and Minds, from provenance, never a faculty: her own organs are her, a session named for her is the
/// operator with her, the operator's own admission is the operator, and anything else names no one.
#[test]
fn who_is_the_mind_or_person_that_ran_it_never_a_faculty() {
    let provenance = |faculty: Faculty, agent: &str, session: &str| PipelineProvenance { faculty, agent: agent.into(), session: session.into(), tool: "t".into(), imported_from: None };
    assert_eq!(super::who(&provenance(Faculty::SelfFaculty, "mind-persona", "mind-20261112T154923445Z"), "aqua"), Who::Her);
    assert_eq!(super::who(&provenance(Faculty::Hands, "mind-self-run-hands-a", "x"), "aqua"), Who::Her);
    assert_eq!(super::who(&provenance(Faculty::Imagination, "nibu-imagination", "nibu-self-2026-11-17"), "nibu"), Who::OperatorWithHer);
    assert_eq!(super::who(&provenance(Faculty::SelfFaculty, "self", "nibu-self-2026-11-17"), "nibu"), Who::OperatorWithHer);
    assert_eq!(super::who(&provenance(Faculty::Operator, "meta", "desk"), "nibu"), Who::Operator);
    for (agent, session) in [("eureka-self", "swarm-shakedown-2026-10-31"), ("hands", "x"), ("aqua", "x"), ("nibuish-hands", "x")] {
        assert_eq!(super::who(&provenance(Faculty::Hands, agent, session), "nibu"), Who::Unknown, "{agent}");
    }
}

/// The coordinator's rule for the digest's words: no faculty name and no count of the pipeline's machinery in any line,
/// whoever ran what moved; ruling titles and "N things still open" are what it says.
#[test]
fn no_rendered_digest_names_a_faculty_or_counts_cut_reports_or_verdicts() {
    let at = |hours: i64| now() - Duration::hours(hours);
    let mut campaigns = Vec::new();
    for (index, who) in [Who::Unknown, Who::Her, Who::OperatorWithHer, Who::Operator].into_iter().enumerate() {
        let events = [Moved::Ruled, Moved::FollowUpOpened, Moved::FollowUpClosed, Moved::Worked].into_iter().map(|what| Admitted { what, at: at(index as i64 + 1), title: (what == Moved::Ruled).then(|| format!("Hated standing is kill on sight, part {index}")), who }).collect();
        campaigns.push(CampaignFacts { slug: format!("camp-{index}"), events, open: 3 });
    }
    campaigns.push(CampaignFacts { slug: "quiet-machinery".into(), events: vec![Admitted { what: Moved::Worked, at: at(1), title: None, who: Who::Unknown }], open: 9 });
    let facts = DomainFacts { campaigns, ..DomainFacts::default() };
    let all = lines(&facts, since(), now(), &names()).join("\n");
    for banned in ["Hands", "Soul", "Imagination", "Self session", "Eyes", "Life", "cut report", "verdict", "follow-up"] {
        assert!(!all.contains(banned), "{banned}: {all}");
    }
    assert!(all.contains("- camp-1: Eureka's own sessions worked on it since Tuesday; ruled \"Hated standing is kill on sight, part 1\"; 3 things still open."), "{all}");
    assert!(all.contains("- camp-2: Meta and Eureka worked on it") && all.contains("- camp-3: Meta worked on it") && all.contains("- camp-0: ruled since Tuesday \"Hated standing"), "{all}");
    assert!(!all.contains("quiet-machinery"), "machinery alone with no one to name and no title is no line: {all}");
}
