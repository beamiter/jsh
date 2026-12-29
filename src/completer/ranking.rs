//! Ranking: which candidates match what was typed, and in what order.
//!
//! Two rules run the whole list. A prefix match keeps the order its source
//! chose, because a curated list of subcommands is already in a useful
//! order and alphabetising it would lose that. Only when nothing starts
//! with the typed text does fuzzy subsequence matching take over, so
//! precise typing is never reordered by a guess.

use super::Completion;

pub fn common_prefix(completions: &[Completion]) -> String {
    let Some(first) = completions.first() else {
        return String::new();
    };
    let mut prefix = first.text.as_str();
    for completion in &completions[1..] {
        if completion.text.starts_with(prefix) {
            continue;
        }
        // The common byte prefix may end inside a scalar, e.g. two
        // different emoji can share their first three bytes.
        let shared = prefix
            .bytes()
            .zip(completion.text.bytes())
            .take_while(|(left, right)| left == right)
            .count();
        prefix = &prefix[..prefix.floor_char_boundary(shared)];
        if prefix.is_empty() {
            break;
        }
    }
    prefix.to_owned()
}

/// A prefix always outranks a fuzzy hit. Reserve zero for misses, even
/// for a match near the end of a long path or command line.
pub fn fuzzy_match_score(text: &str, pattern: &str) -> i32 {
    const EXACT: i32 = 1000;
    const MAX_FUZZY: i32 = 750;
    if pattern.is_empty() {
        return EXACT;
    }
    let mut count = 0;
    let mut end = 0;
    let mut score = 500_i64;
    if !walk_matches(text, pattern, |pos, _| {
        score += 10;
        if pos == end && end != 0 {
            score += 5; // contiguous run
        }
        score -= pos.saturating_sub(end.max(1)) as i64;
        end = pos + 1;
        count += 1;
    }) {
        return 0;
    }
    if end == count {
        let suffix = text.len().saturating_sub(pattern.len());
        return EXACT - suffix.min((EXACT - MAX_FUZZY - 1) as usize) as i32;
    }
    score.clamp(1, i64::from(MAX_FUZZY)) as i32
}

/// Borrow lowercase ASCII filenames during case-insensitive path fallback.
pub(super) fn lowered(text: &str) -> std::borrow::Cow<'_, str> {
    if text.bytes().any(|byte| byte.is_ascii_uppercase()) || !text.is_ascii() {
        std::borrow::Cow::Owned(text.to_lowercase())
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Move the candidates this command has had accepted before to the front,
/// highest frecency first, keeping every other candidate in its existing
/// order behind them.
///
/// A stable partition, not a re-sort: the ranking a source chose still holds
/// for everything that has no history, and nothing is added or dropped.
pub(super) fn promote_accepted(completions: Vec<Completion>, cmd: &str) -> Vec<Completion> {
    if cmd.is_empty() || completions.len() < 2 {
        return completions;
    }
    let Ok(db) = crate::accepted::get_accepted_db().lock() else {
        return completions;
    };
    let scores = db.scores_for(cmd);
    if scores.is_empty() {
        return completions;
    }
    let mut accepted: Vec<(f64, Completion)> = Vec::new();
    let mut rest = Vec::with_capacity(completions.len());
    for completion in completions {
        match scores.get(completion.text.as_str()) {
            Some(score) => accepted.push((*score, completion)),
            None => rest.push(completion),
        }
    }
    accepted.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut ranked: Vec<Completion> = accepted.into_iter().map(|(_, item)| item).collect();
    ranked.extend(rest);
    ranked
}

/// Which characters of `text` the typed `pattern` matched, as byte offsets.
///
/// The same subsequence walk the score uses, so what a menu underlines is
/// exactly what made a candidate rank where it did. An empty pattern matches
/// nothing to highlight, and text the pattern does not match at all yields
/// no offsets rather than a partial run.
pub fn match_positions(text: &str, pattern: &str) -> Vec<usize> {
    let mut positions = Vec::new();
    if walk_matches(text, pattern, |_, offset| positions.push(offset)) {
        positions
    } else {
        Vec::new()
    }
}

/// Filter the menu without allocating highlight positions for offscreen
/// candidates. An empty query restores all candidates from the original Tab.
pub(crate) fn matches_subsequence(text: &str, pattern: &str) -> bool {
    walk_matches(text, pattern, |_, _| {})
}

/// Report both scalar positions for scoring and byte offsets for rendering.
/// Fold one character at a time so a lowercase expansion (e.g. İ) cannot
/// introduce a match that the editor has no corresponding glyph to mark.
fn walk_matches(text: &str, pattern: &str, mut matched: impl FnMut(usize, usize)) -> bool {
    if text.is_ascii() && pattern.is_ascii() {
        if pattern.len() > text.len() {
            return false;
        }
        let mut bytes = text.bytes().enumerate();
        return pattern.bytes().all(|wanted| {
            let Some((pos, _)) = bytes.find(|(_, ch)| ch.eq_ignore_ascii_case(&wanted)) else {
                return false;
            };
            matched(pos, pos);
            true
        });
    }

    let fold = |ch: char| {
        if ch.is_ascii() {
            ch.to_ascii_lowercase()
        } else {
            ch.to_lowercase().next().unwrap_or(ch)
        }
    };
    let mut chars = text.char_indices().enumerate();
    pattern.chars().map(fold).all(|wanted| {
        let Some((pos, (offset, _))) = chars.find(|(_, (_, ch))| fold(*ch) == wanted) else {
            return false;
        };
        matched(pos, offset);
        true
    })
}

/// Commands and variables expose at most 50 rows. Keep only contenders
/// while scanning the cached list, cloning the winners once at the end.
/// Insert after equal keys to preserve the source order of tied results.
pub(super) fn top_matches<'a>(
    candidates: impl Iterator<Item = &'a Completion>,
    pattern: &str,
    unique_names: bool,
    mut eligible: impl FnMut(&Completion) -> bool,
) -> Vec<Completion> {
    const LIMIT: usize = 50;
    let mut best: Vec<(_, &Completion)> = Vec::new();
    for candidate in candidates {
        let score = fuzzy_match_score(&candidate.text, pattern);
        if score == 0 {
            continue;
        }
        let key = (std::cmp::Reverse(score), candidate.text.len());
        if best.len() == LIMIT && best.last().is_some_and(|(worst, _)| *worst <= key) {
            continue;
        }
        if !eligible(candidate) {
            continue;
        }
        let index = best.partition_point(|(other, _)| *other <= key);
        // Duplicates have the same rank. An evicted name can never make
        // the cut again, so only the selected names need to be checked.
        if unique_names
            && best[..index]
                .iter()
                .rev()
                .take_while(|(other, _)| *other == key)
                .any(|(_, item)| item.text == candidate.text)
        {
            continue;
        }
        if best.len() == LIMIT {
            best.pop();
        }
        best.insert(index, (key, candidate));
    }
    best.into_iter().map(|(_, item)| item.clone()).collect()
}

/// Prefix matches in their source order when any exist; otherwise
/// fuzzy-ranked subsequence matches, so `git chk<TAB>` still finds checkout
/// without prefix matches losing their curated order.
pub(super) fn rank_prefix_then_fuzzy(
    completions: Vec<Completion>,
    pattern: &str,
) -> Vec<Completion> {
    if pattern.is_empty() {
        return completions;
    }
    if completions.iter().any(|c| c.text.starts_with(pattern)) {
        completions
            .into_iter()
            .filter(|c| c.text.starts_with(pattern))
            .collect()
    } else {
        filter_completions(completions, pattern)
    }
}

/// Filter completions using fuzzy matching
pub fn filter_completions(completions: Vec<Completion>, pattern: &str) -> Vec<Completion> {
    let mut scored: Vec<(Completion, i32)> = completions
        .into_iter()
        .map(|c| {
            let score = fuzzy_match_score(&c.text, pattern);
            (c, score)
        })
        .filter(|(_, score)| *score > 0)
        .collect();

    // Sort by score descending, then by text length (shorter is better)
    scored.sort_by(|a, b| {
        let score_cmp = b.1.cmp(&a.1);
        if score_cmp == std::cmp::Ordering::Equal {
            a.0.text.len().cmp(&b.0.text.len())
        } else {
            score_cmp
        }
    });

    scored.into_iter().map(|(c, _)| c).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_ranking_matches_full_stable_sort() {
        let candidates: Vec<_> = (0..1500)
            .map(|i| {
                let stem = ["other", "checkout", "cache", "cmd", "cherry", "中"][i % 6];
                let text = format!("{stem}{}", i % 117);
                Completion::new(text, super::super::CompletionKind::Command)
                    .with_desc(&i.to_string())
            })
            .collect();
        for pattern in ["", "c", "ch", "中", "c1", "missing"] {
            for unique in [true, false] {
                let eligible = |c: &Completion| !c.text.ends_with('7');
                let selected = top_matches(candidates.iter(), pattern, unique, eligible);
                let mut seen = std::collections::HashSet::new();
                let expected: Vec<_> = filter_completions(candidates.clone(), pattern)
                    .into_iter()
                    .filter(eligible)
                    .filter(|c| !unique || seen.insert(c.text.clone()))
                    .take(50)
                    .map(|c| c.description)
                    .collect();
                // The description uniquely identifies the original row,
                // including which duplicate survived the cut.
                assert_eq!(
                    selected
                        .into_iter()
                        .map(|c| c.description)
                        .collect::<Vec<_>>(),
                    expected
                );
            }
        }
    }

    #[test]
    fn ranking_and_menu_use_the_same_unicode_matches() {
        for (text, pattern, expected) in [
            ("İstanbul", "is", vec![0, 2]),
            ("İ", "i\u{307}", vec![]),
            ("istanbul", "İs", vec![0, 1]),
            ("ΟΣ", "οσ", vec![0, 2]),
            ("$HOME_DIR", "$hd", vec![0, 1, 6]),
        ] {
            assert_eq!(match_positions(text, pattern), expected);
            assert_eq!(matches_subsequence(text, pattern), !expected.is_empty());
            assert_eq!(fuzzy_match_score(text, pattern) > 0, !expected.is_empty());
        }
    }

    #[test]
    fn long_matches_survive_and_prefixes_outrank_subsequences() {
        let padding = "x".repeat(2048);
        let late = fuzzy_match_score(&format!("{padding}ab"), "ab");
        let prefix = fuzzy_match_score(&format!("ab{padding}"), "ab");
        assert!(late > 0 && late < prefix);
        assert!(prefix > fuzzy_match_score("cab", "ab"));
        assert!(fuzzy_match_score("cab", "ab") > fuzzy_match_score("acb", "ab"));
        assert_eq!(fuzzy_match_score(&padding, "ab"), 0);
    }
}
