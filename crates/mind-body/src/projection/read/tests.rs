//! What a read is and how it is handed to her (map 16.22.3): the repo grammar, the web address she must have in front of
//! her, the clip with its count, the fenced bridge, and the recorded reads a harness run performs.

use super::*;
use crate::projection::select::Forms;

fn her() -> Forms {
    Forms { subj: "she", cap_subj: "She", obj: "her", poss: "her", be: "is", has: "has", s: "s" }
}

#[test]
fn a_repo_target_is_a_public_gamecult_repo_file_pull_request_or_commit() {
    for good in ["GameCult/Lodur", "GameCult/Lodur/docs/plan.md", "GameCult/Lodur#12", "GameCult/Lodur@4b2c9e1", "GameCult/Aetheria-legacy"] {
        assert_eq!(repo_target(good).as_deref(), Some(good), "{good}");
    }
    for bad in ["Other/Lodur", "GameCult/", "GameCult/../x", "GameCult/Lodur/../../etc", "GameCult/Lodur#x", "GameCult/Lodur@xyz", "GameCult/Lo dur", "https://eureka.gamecult.org/forge/GameCult/Lodur", "GameCult/Lodur?raw=1"] {
        assert_eq!(repo_target(bad), None, "{bad}");
    }
}

#[test]
fn a_result_is_fenced_after_codes_bridge_and_a_failure_says_why() {
    let bridge = bridge(her(), "GameCult/Lodur#12 on the forge", Ok("A body with ```code``` and ````more````."));
    assert!(bridge.starts_with("Then she reads GameCult/Lodur#12 on the forge:\n\n`````\nA body with"), "{bridge}");
    assert!(bridge.ends_with("````more````.\n`````"), "the fence is longer than any run inside: {bridge}");
    assert_eq!(super::bridge(her(), "her own mind", Err(ReadFailure::Private)), "Then she reaches for her own mind and cannot read it: it is private.");
}

#[test]
fn a_result_past_its_cap_is_clipped_with_a_count() {
    assert_eq!(clipped("short", 10), "short");
    let long = "é".repeat(10);
    let cut = clipped(&long, 5);
    assert!(cut.starts_with("éé\n[") && cut.ends_with(" more bytes not shown here]") && cut.contains("[16 more bytes"), "{cut}");
}

#[test]
fn a_fixture_answers_what_was_recorded_and_nothing_else() {
    let fixture: ReadFixture = toml::from_str::<std::collections::BTreeMap<String, ReadFixture>>(
        r#"
        [[read]]
        kind = "repo"
        target = "GameCult/Lodur#12"
        text = "Reflex: the knee bends first."
        [[read]]
        kind = "web"
        target = "https://example.org/private"
        refused = "private"
        "#,
    )
    .unwrap()
    .remove("read")
    .unwrap();
    let since = Utc::now();
    assert_eq!(fixture.read(&ReadRequest::Repo("GameCult/Lodur#12".into()), since), Ok("Reflex: the knee bends first.".into()));
    assert_eq!(fixture.read(&ReadRequest::Web("https://example.org/private".into()), since), Err(ReadFailure::Private));
    assert_eq!(fixture.read(&ReadRequest::Mind("the knee".into()), since), Err(ReadFailure::NotFound));
}

/// Soul at 7d43695: a repo read (and so a domain read of a repo) lists merged and closed pull requests only, never an open
/// one by title, as the digest never does (map 16.22.2).
#[test]
fn a_repo_read_lists_no_open_pull_request_by_title() {
    struct Forge(std::cell::RefCell<Vec<String>>);
    impl ForgeGet for Forge {
        fn get(&self, path: &str) -> anyhow::Result<(u16, String)> {
            self.0.borrow_mut().push(path.to_owned());
            let body = if path.contains("/pulls") {
                serde_json::json!([
                    { "number": 3, "title": "OPEN-PR-SENTINEL", "state": "open", "merged": false, "user": { "login": "nibu" } },
                    { "number": 2, "title": "Reflex: the knee bends first", "state": "closed", "merged": true, "user": { "login": "nibu" } },
                    { "number": 1, "title": "An idea let go", "state": "closed", "merged": false, "user": { "login": "kiko" } },
                ])
            } else {
                serde_json::json!({ "description": "A physics character middleware." })
            };
            Ok((200, body.to_string()))
        }
    }
    let forge = Forge(std::cell::RefCell::default());
    let text = repo_read(&forge, "GameCult/Lodur").unwrap();
    assert!(!text.contains("OPEN-PR-SENTINEL") && text.contains("- #2 Reflex: the knee bends first (merged, opened by nibu)") && text.contains("- #1 An idea let go (closed, opened by kiko)"), "{text}");
    assert!(forge.0.borrow().iter().any(|path| path.contains("pulls?state=closed")), "{:?}", forge.0.borrow());
}

/// K28 (map 16.24.3): a search of one repo's issues and pull requests by her words finds an older change by its title,
/// and a search with nothing found is not found.
#[test]
fn k28_a_search_finds_an_older_change_by_her_words() {
    assert_eq!(repo_target("GameCult/Bifrost?q=consent receipt").as_deref(), Some("GameCult/Bifrost?q=consent receipt"));
    assert_eq!(repo_target("gamecult/Bifrost?q=consent   receipt").as_deref(), Some("GameCult/Bifrost?q=consent receipt"), "the org case-blind, the words spaced once");
    assert_eq!(ReadRequest::Repo("GameCult/BIFROST?q=Consent  Receipt".into()).normal(), ReadRequest::Repo("gamecult/bifrost?q=consent receipt".into()).normal());
    for bad in ["GameCult/Bifrost?q=", "GameCult/Bifrost?x=1", "GameCult/Bifrost?q=a&state=open", "GameCult/Bifrost?q=../x"] {
        assert_eq!(repo_target(bad), None, "{bad}");
    }
    struct Forge(std::cell::RefCell<Vec<String>>, bool);
    impl ForgeGet for Forge {
        fn get(&self, path: &str) -> anyhow::Result<(u16, String)> {
            self.0.borrow_mut().push(path.to_owned());
            let found = if self.1 { serde_json::json!([{ "number": 89, "title": "Chat sign-in gates on a live consent receipt", "state": "closed", "pull_request": { "merged": true }, "user": { "login": "heimdall" }, "created_at": "2026-11-12T10:00:00Z" }]) } else { serde_json::json!([]) };
            Ok((200, found.to_string()))
        }
    }
    let forge = Forge(std::cell::RefCell::default(), true);
    assert_eq!(repo_read(&forge, "GameCult/Bifrost?q=consent receipt").unwrap(), format!("- #89 Chat sign-in gates on a live consent receipt (pull request merged, opened by heimdall, 2026-11-12)
{TITLES_ONLY}"));
    assert_eq!(forge.0.borrow()[0], "/api/v1/repos/GameCult/Bifrost/issues?state=all&q=consent%20receipt&limit=10");
    assert_eq!(repo_read(&Forge(std::cell::RefCell::default(), false), "GameCult/Bifrost?q=nothing here"), Err(ReadFailure::NotFound));
    assert_eq!(ReadRequest::Repo("GameCult/Bifrost?q=consent receipt".into()).what(her()), "a search of GameCult/Bifrost for \"consent receipt\"");
}

/// Soul's R7: the fixture reads by normal form, and a search no entry records searches the titles of the repo's recorded
/// pull requests and issues for all its words.
#[test]
fn r7_a_fixture_search_matches_the_titles_of_its_recorded_changes() {
    let fixture: ReadFixture = serde_json::from_value(serde_json::json!([
        { "kind": "repo", "target": "GameCult/Bifrost#89", "text": "Consent receipt for door grants\nThe body of it." },
        { "kind": "repo", "target": "GameCult/Bifrost#90", "text": "Sign-in gate" },
        { "kind": "repo", "target": "GameCult/Lodur#4", "text": "Consent for reflexes" },
    ]))
    .unwrap();
    let since = Utc::now();
    let search = |target: &str| fixture.read(&ReadRequest::Repo(target.into()), since);
    assert_eq!(search("GameCult/Bifrost?q=consent receipt"), Ok(format!("- #89 Consent receipt for door grants
{TITLES_ONLY}")));
    assert_eq!(search("GameCult/Bifrost?q=body"), Ok(format!("- #89 Consent receipt for door grants
{TITLES_ONLY}")), "the body counts as the forge's does");
    assert_eq!(search("GameCult/Bifrost?q=consent rec"), Err(ReadFailure::NotFound), "whole words only");
    assert_eq!(search("gamecult/bifrost?q=Consent"), Ok(format!("- #89 Consent receipt for door grants
{TITLES_ONLY}")), "the repo's own changes only, case-blind");
    assert_eq!(search("GameCult/Bifrost?q=consent signature"), Err(ReadFailure::NotFound));
    assert_eq!(search("gamecult/BIFROST#90"), Ok("Sign-in gate".into()), "a recorded read by its normal form");
}

/// Soul's R7, against a recorded copy of the live forge's answer to `GameCult/Bifrost?q=consent` (2026-11-21): the forge
/// returned ten; only a result whose title or body holds every word of hers counts. Two bodies say "consent" (#87, #71);
/// the other eight are dropped. "consent receipt" leaves #71 alone, and words none of them hold are an honest not-found.
#[test]
fn r7_a_live_search_keeps_only_results_that_hold_her_words() {
    struct Recorded;
    impl ForgeGet for Recorded {
        fn get(&self, _path: &str) -> anyhow::Result<(u16, String)> {
            Ok((200, include_str!("../fixtures/forge-bifrost-q-consent.json").to_owned()))
        }
    }
    let kept = repo_read(&Recorded, "GameCult/Bifrost?q=consent").unwrap();
    assert!(kept.starts_with("- #87 ") && kept.lines().count() == 3 && kept.ends_with(TITLES_ONLY) && kept.lines().nth(1).is_some_and(|line| line.starts_with("- #71 ")), "{kept}");
    assert!(repo_read(&Recorded, "GameCult/Bifrost?q=CONSENT receipt").unwrap().starts_with("- #71 "));
    assert_eq!(repo_read(&Recorded, "GameCult/Bifrost?q=consent signature"), Err(ReadFailure::NotFound));
    assert_eq!(repo_read(&Recorded, "GameCult/Bifrost?q=sealion"), Err(ReadFailure::NotFound));
}

/// Soul's R8: a search's normal form is its content words, lowercased, lightly stemmed and sorted; a number loses its
/// leading zeros.
#[test]
fn r8_a_search_and_a_number_have_one_normal_form() {
    let normal = |target: &str| ReadRequest::Repo(target.into()).normal();
    assert_eq!(normal("GameCult/Bifrost?q=Merge pages and notices"), "repo:gamecult/bifrost?q=merge notice page");
    assert_eq!(normal("GameCult/Bifrost?q=the notice, page merge"), normal("GameCult/Bifrost?q=Merge pages and notices"));
    assert_eq!(normal("GameCult/Bifrost#089"), normal("gamecult/bifrost#89"));
    assert_eq!(normal("GameCult/Bifrost#0"), "repo:gamecult/bifrost#0");
    assert_eq!(normal("GameCult/Bifrost?q=queries class"), "repo:gamecult/bifrost?q=class query");
}

/// Soul's R9: one matcher, stemmed as the normal form is, in the fixture and the live path alike: "merge pages" and "page
/// merge" find the same, and "consent receipts" finds what "consent receipt" finds, live as in the fixture.
#[test]
fn r9_one_matcher_stems_for_the_fixture_and_the_live_forge() {
    let fixture: ReadFixture = serde_json::from_value(serde_json::json!([
        { "kind": "repo", "target": "GameCult/Bifrost#87", "text": "Merge pages and notices\nProve both." },
        { "kind": "repo", "target": "GameCult/Bifrost#59", "text": "Chat sign-in needs a live consent receipt" },
    ]))
    .unwrap();
    let since = Utc::now();
    let search = |target: &str| fixture.read(&ReadRequest::Repo(target.into()), since);
    assert_eq!(search("GameCult/Bifrost?q=merge pages"), search("GameCult/Bifrost?q=page merge"));
    assert!(search("GameCult/Bifrost?q=merge pages").is_ok_and(|found| found.contains("#87")));
    assert_eq!(search("GameCult/Bifrost?q=consent receipts"), search("GameCult/Bifrost?q=consent receipt"));
    assert!(search("GameCult/Bifrost?q=consent receipts").is_ok_and(|found| found.contains("#59")));
    struct Recorded;
    impl ForgeGet for Recorded {
        fn get(&self, _path: &str) -> anyhow::Result<(u16, String)> {
            Ok((200, include_str!("../fixtures/forge-bifrost-q-consent.json").to_owned()))
        }
    }
    assert_eq!(repo_read(&Recorded, "GameCult/Bifrost?q=consent receipts"), repo_read(&Recorded, "GameCult/Bifrost?q=consent receipt"));
    assert!(repo_read(&Recorded, "GameCult/Bifrost?q=consent receipts").unwrap().starts_with("- #71 "));
}

/// Soul's R9: a fixture search lists a change once by its number, even when its recorded text opens with the number.
#[test]
fn r9_a_fixture_search_says_the_number_once() {
    let fixture: ReadFixture = serde_json::from_value(serde_json::json!([{ "kind": "repo", "target": "GameCult/Bifrost#87", "text": "#87 Merge pages and notices (opened by heimdall, merged)

Prove both." }])).unwrap();
    assert_eq!(fixture.read(&ReadRequest::Repo("GameCult/Bifrost?q=merge pages".into()), Utc::now()), Ok(format!("- #87 Merge pages and notices (opened by heimdall, merged)
{TITLES_ONLY}")));
}

/// R19, Heimdall: he described a pull request's contents after a read that returned only titles. Every read whose result
/// is titles says so, and a read that returns the text does not. The recorded reads of a simulation say what live says
/// (Soul s1, titles-only-gaps), and a rulings list marks only the rows that lack text (mixed-rulings-say-titles-only).
#[test]
fn a_read_that_returns_only_titles_says_the_contents_were_not_read() {
    let fixture: ReadFixture = serde_json::from_value(serde_json::json!([
        { "kind": "repo", "target": "GameCult/Bifrost#87", "text": "#87 Merge pages and notices\nThe body." },
        { "kind": "repo", "target": "GameCult/Bifrost", "text": "A door.\n\nRecent pull requests, merged and closed:\n- #87 Merge pages and notices (merged, opened by heimdall)" },
        { "kind": "repo", "target": "GameCult/Bifrost/README.md", "text": "The readme." },
        { "kind": "mind", "target": "passkey cooling-off", "text": "- A ruling title" },
        { "kind": "web", "target": "http://example.org/", "text": "A page." }
    ]))
    .unwrap();
    let read = |request: ReadRequest| fixture.read(&request, Utc::now()).unwrap();
    let search = read(ReadRequest::Repo("GameCult/Bifrost?q=merge pages".into()));
    assert!(search.ends_with(TITLES_ONLY) && TITLES_ONLY.contains("contents were not read"), "{search}");
    assert!(read(ReadRequest::Repo("GameCult/Bifrost".into())).ends_with(TITLES_ONLY));
    assert!(read(ReadRequest::Mind("passkey cooling-off".into())).ends_with(TITLES_ONLY));
    for whole in [read(ReadRequest::Repo("GameCult/Bifrost#87".into())), read(ReadRequest::Repo("GameCult/Bifrost/README.md".into())), read(ReadRequest::Web("http://example.org/".into()))] {
        assert!(!whole.contains(TITLES_ONLY), "a read of the text is not titles only: {whole}");
    }
    let named = rulings_text([("Ruling one", None), ("Ruling two", Some("The text."))]).unwrap();
    assert_eq!(named, "- Ruling one (title only: the ruling was not read)\n- Ruling two: The text.");
}

/// Soul s2 (live-titles-only-unpinned; m10, m11): the live repo root and the live recall end with the titles-only line, and
/// the live opening of one pull request does not.
#[test]
fn the_live_root_listing_and_recall_say_titles_only() {
    struct Forge;
    impl ForgeGet for Forge {
        fn get(&self, path: &str) -> anyhow::Result<(u16, String)> {
            let body = if path.contains("/pulls/") {
                serde_json::json!({ "number": 3, "title": "A title", "state": "closed", "merged": true, "user": { "login": "nibu" }, "body": "The whole body." })
            } else if path.contains("/pulls") {
                serde_json::json!([{ "number": 3, "title": "A title", "state": "closed", "merged": true, "user": { "login": "nibu" } }])
            } else {
                serde_json::json!({ "description": "A repo." })
            };
            Ok((200, body.to_string()))
        }
    }
    assert!(repo_read(&Forge, "GameCult/Lodur").unwrap().ends_with(TITLES_ONLY));
    assert!(!repo_read(&Forge, "GameCult/Lodur#3").unwrap().contains(TITLES_ONLY));
    let facts = PipelineFacts::Target { revision: 1, invariants: Vec::new() };
    assert!(recall_text([&facts]).unwrap().ends_with(TITLES_ONLY));
    assert_eq!(recall_text([]), Err(ReadFailure::NotFound));
}
