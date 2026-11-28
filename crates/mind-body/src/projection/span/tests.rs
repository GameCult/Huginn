//! Ghostlight's locator tests (`ghostlight-persona-projection` at `c43eb54`), copied for Huginn's locator, and its fold.

use super::*;

fn verbatim<'a>(source: &'a str, quote: &str) -> Option<&'a str> {
    locate(source, quote).map(|span| &source[span.start..span.end])
}

/// K47 (map 16.30.4): a quote with `'` and `"` against a source with `’` and `”` returns the source's span, and the
/// source's text at it.
#[test]
fn k47_fold_maps_back_to_source_bytes() {
    let source = "Meta said \u{201C}don\u{2019}t post it\u{201D} \u{2014} so I wait.";
    let span = locate(source, "\"don't post it\" - so").expect("the folded quote locates");
    assert_eq!(&source[span.start..span.end], "\u{201C}don\u{2019}t post it\u{201D} \u{2014} so");
    assert_eq!(span.start, "Meta said ".len());
    assert_eq!(verbatim("a\u{00A0}b c", "a b"), Some("a\u{00A0}b"));
    assert_eq!(verbatim("I can\u{2019}t go", "I can't"), Some("I can\u{2019}t"));
    // Negative: a fold does not make a mid-word quote whole.
    assert_eq!(locate("I can\u{2019}t go", "I can"), None);
}

#[test]
fn a_mid_word_quote_is_refused() {
    assert_eq!(locate("I cannot go", "I can"), None);
}

#[test]
fn a_whole_word_quote_is_accepted() {
    assert_eq!(locate("I cannot go", "I cannot"), Some(Span { start: 0, end: "I cannot".len() }));
}

#[test]
fn a_span_equal_to_the_whole_source_is_accepted() {
    let source = "I cannot go";
    assert_eq!(locate(source, source), Some(Span { start: 0, end: source.len() }));
}

#[test]
fn a_later_boundary_valid_occurrence_is_found_after_an_invalid_first() {
    let source = "The subcat and the cat both purred.";
    assert_eq!(locate(source, "cat").map(|span| span.start), source.rfind("cat"));
}

#[test]
fn a_span_with_punctuation_at_its_edges_is_handled() {
    assert_eq!(verbatim("She said, \"Wait for the bell,\" and left.", "Wait for the bell"), Some("Wait for the bell"));
}

#[test]
fn a_quote_split_by_an_apostrophe_contraction_is_refused() {
    assert_eq!(locate("I can't go", "I can"), None);
}

#[test]
fn a_quote_ending_before_a_combining_mark_is_refused() {
    assert_eq!(locate("the cafe\u{0301} is open", "the cafe"), None);
}

#[test]
fn a_quote_ending_before_an_underscore_is_refused() {
    assert_eq!(locate("run_fast", "run"), None);
}

#[test]
fn a_cjk_quote_with_no_surrounding_whitespace_is_accepted() {
    assert_eq!(verbatim("我不能去", "我不"), Some("我不"));
}

#[test]
fn a_quote_with_a_leading_space_is_accepted() {
    assert_eq!(verbatim("I cannot go", " cannot"), Some(" cannot"));
}

#[test]
fn a_quote_ending_before_a_hyphen_is_accepted() {
    assert_eq!(verbatim("please re-enter the code", "re"), Some("re"));
}

#[test]
fn a_quote_ending_before_a_period_between_letters_reports_the_crate_result() {
    assert_eq!(locate("Stop.Now", "Stop."), None);
}

#[test]
fn an_overlapping_later_candidate_is_found_after_a_rejected_earlier_one() {
    let source = "Juno no no";
    assert_eq!(locate(source, "no no"), Some(Span { start: 5, end: source.len() }));
}

#[test]
fn a_second_overlapping_candidate_is_found_after_a_rejected_first() {
    let source = "xab ab ab";
    assert_eq!(locate(source, "ab ab"), Some(Span { start: 4, end: source.len() }));
}

#[test]
fn a_whitespace_only_span_is_still_accepted() {
    assert_eq!(verbatim("left  right", "  "), Some("  "));
}

#[test]
fn a_punctuation_only_span_is_still_accepted() {
    assert_eq!(verbatim("Wait... now", "..."), Some("..."));
}

#[test]
fn a_multibyte_overlapping_candidate_is_found_after_a_rejected_mid_word_one() {
    let source = "xéé éé éé";
    let span = locate(source, "éé éé").expect("the boundary-valid occurrence locates");
    assert_eq!((span.end, &source[span.start..span.end]), (source.len(), "éé éé"));
    assert_ne!(span.start, 1, "the mid-word candidate right after the leading x must be rejected");
}

/// No timing assertion: the point is that this completes promptly under `cargo test`.
#[test]
fn locate_completes_over_a_long_source() {
    assert_eq!(locate(&"a".repeat(64_000), "aa"), None, "no interior boundary exists inside one 64k-char word");
}

/// Boundaries that share the quote's own long prefix: `starts_with` scans nearly the whole quote at each.
#[test]
fn locate_is_fast_over_many_boundaries_and_a_shared_prefix_quote() {
    let source = ("a".repeat(20_000) + " ").repeat(100);
    assert_eq!(locate(&source, &("a".repeat(19_999) + "b")), None);
}

#[test]
fn locate_returns_the_leftmost_boundary_valid_candidate() {
    assert_eq!(locate("cat cat cat", "cat").map(|span| span.start), Some(0));
}

#[test]
fn locate_refuses_an_empty_quote() {
    assert_eq!(locate("anything the source might hold", ""), None);
}
