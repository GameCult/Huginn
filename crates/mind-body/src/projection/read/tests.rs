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
        assert_eq!(repo_target(good), Some(good), "{good}");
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
