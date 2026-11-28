//! Huginn's one locator of a quote (map 16.30.4, K47): "the Interpreter, a model that retypes text, quoted this passage
//! of the source". Every check in `commit.rs` and `interpret.rs` that a quote stands in a source goes through `locate`.
//!
//! It is Ghostlight's `SourceSpan::locate` (`ghostlight-persona-projection` at `c43eb54`): the first occurrence of the
//! quote whose start and end both land on a Unicode word boundary (UAX #29), each candidate a boundary the segmenter
//! reports, rejected first on its first byte. Huginn's contract adds one thing: models normalise typographic punctuation,
//! so both texts are compared under `fold`, which maps one char to one char. The fold is computed over chars, so a span
//! found in the folded source maps back exactly to the source's own bytes, and the span returned is the source's.
//!
//! What it gives up: multi-char typographic forms (`…` against `...`) are not folded, and fixes no longer flow between
//! this and Ghostlight's locator.

use unicode_segmentation::UnicodeSegmentation;

/// A located quote: the byte range of the source it stands in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
}

/// The one char typographic punctuation is compared as: curly and modifier apostrophes as `'`, curly double quotes as
/// `"`, en and em dashes as `-`, a no-break space as a space. The one fold table of `projection/` (map 16.31.4, K52):
/// every comparison of her words with anyone's reads typographic punctuation as the locator does.
pub(crate) fn fold(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{02BC}' => '\'',
        '\u{201C}' | '\u{201D}' => '"',
        '\u{2013}' | '\u{2014}' => '-',
        '\u{00A0}' => ' ',
        other => other,
    }
}

/// `text` with every char folded (`fold`): how two texts are compared as the same words, or one found in another, with
/// their case kept (K56).
pub(crate) fn fold_text(text: &str) -> String {
    text.chars().map(fold).collect()
}

/// The words of `text` as every comparison of her words with anyone's reads them (map 16.31.4, K52): folded,
/// lowercased, split at every char that is neither alphanumeric nor `'`, the empty pieces dropped, so a curly
/// apostrophe joins a word as a straight one does. The one word split for likeness: `narrate::words` counts length.
pub(crate) fn tokens(text: &str) -> impl Iterator<Item = String> {
    let folded = fold_text(text).to_lowercase();
    folded.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|word| !word.is_empty()).map(str::to_owned).collect::<Vec<_>>().into_iter()
}

/// `text` folded, with the byte offset in `text` of each char of the folded text, and `text.len()` last.
fn folded(text: &str) -> (String, Vec<usize>, Vec<usize>) {
    let mut out = String::with_capacity(text.len());
    let mut from: Vec<usize> = Vec::with_capacity(text.len() + 1);
    let mut at: Vec<usize> = Vec::with_capacity(text.len() + 1);
    for (byte, c) in text.char_indices() {
        from.push(byte);
        at.push(out.len());
        out.push(fold(c));
    }
    from.push(text.len());
    at.push(out.len());
    (out, from, at)
}

/// The first occurrence of `quote` in `source`, under `fold`, that lands on a word boundary at both ends; the span is the
/// source's bytes. An empty quote locates nowhere.
pub(crate) fn locate(source: &str, quote: &str) -> Option<Span> {
    let (source_folded, source_bytes, folded_bytes) = folded(source);
    let quote = fold_text(quote);
    let &first = quote.as_bytes().first()?;
    let mut boundaries: Vec<usize> = source_folded.split_word_bound_indices().map(|(byte, _)| byte).collect();
    boundaries.push(source_folded.len());
    let haystack = source_folded.as_bytes();
    for start in boundaries.iter().copied() {
        if haystack.get(start) != Some(&first) || !source_folded.get(start..).is_some_and(|candidate| candidate.starts_with(quote.as_str())) {
            continue;
        }
        let end = start + quote.len();
        if boundaries.binary_search(&end).is_ok() {
            // Both ends are char starts of the folded text (word boundaries are), so each maps to its char's source byte.
            let back = |at: usize| folded_bytes.binary_search(&at).ok().map(|char_at| source_bytes[char_at]);
            return Some(Span { start: back(start)?, end: back(end)? });
        }
    }
    None
}

#[cfg(test)]
mod tests;
