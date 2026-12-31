//! How well what was typed matches a name: the scoring behind search that forgives typing
//! mistakes.
//!
//! The copy of the library that is searched, and going through it, are each app's own. This
//! is what they have to agree on for the same words to find the same things in the same
//! order: how many slips of the keyboard lie between two words, how like a library's word a
//! typed one is, and what a song, album or artist scores against everything typed.

pub mod lyrics;

/// How many single-letter slips (a letter wrong, missing, extra, or two swapped) separate
/// two words; anything over `limit` comes back as `limit + 1`.
pub fn slips(a: &[char], b: &[char], limit: usize) -> usize {
    if a.len().abs_diff(b.len()) > limit {
        return limit + 1;
    }
    let mut before: Vec<usize> = vec![0; b.len() + 1];
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current: Vec<usize> = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        current[0] = i;
        let mut least = current[0];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (previous[j] + 1).min(current[j - 1] + 1).min(previous[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(before[j - 2] + 1);
            }
            current[j] = best;
            least = least.min(best);
        }
        if least > limit {
            return limit + 1;
        }
        std::mem::swap(&mut before, &mut previous);
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()].min(limit + 1)
}

/// How well a typed word matches a word from the library, from 0 (not at all) to 1 (the
/// same word). The start of a word counts nearly as much, since the rest may yet be typed;
/// a slip or two is forgiven in words long enough for that not to match everything.
pub fn likeness(typed: &[char], word: &[char]) -> f32 {
    if typed == word {
        return 1.0;
    }
    if word.starts_with(typed) {
        return 0.85 + 0.1 * typed.len() as f32 / word.len() as f32;
    }
    let limit = match typed.len() {
        0..=3 => return 0.0,
        4..=7 => 1,
        _ => 2,
    };
    // A short word is only taken for a mistyping of one that starts the same way. Without
    // that, four or five letters are near enough to a good many words that have nothing to
    // do with them: "home" would find "Someday".
    if typed.len() <= 5 && typed.first() != word.first() {
        return 0.0;
    }
    let whole = slips(typed, word, limit);
    if whole <= limit {
        return if whole == 1 { 0.75 } else { 0.6 };
    }
    // A mistyped start of a longer word: "masi" for "maisie".
    let mut best = limit + 1;
    for length in typed.len().saturating_sub(1)..=(typed.len() + 1).min(word.len().saturating_sub(1)) {
        best = best.min(slips(typed, &word[..length], limit));
    }
    // Worth much less than a whole word that's nearly right: it's a guess on a guess.
    match best {
        1 => 0.4,
        2 if limit == 2 => 0.3,
        _ => 0.0,
    }
}

/// One thing's match against what was typed.
#[derive(Default, Clone, Copy)]
pub struct Match {
    /// Overall, counting every field.
    pub score: f32,
    /// Counting the name (or title) alone; 0 if some typed word isn't in it.
    pub name: f32,
}

/// Whether a name joins its words with a sign that is read "and": "Simon & Garfunkel".
/// Folding leaves nothing of the sign, so this is asked of the name as it is written.
pub fn has_and_sign(name: &str) -> bool {
    name.contains(['&', '+'])
}

/// Which of the typed words may be found in such a sign: an "and" with another word typed
/// before it. By itself, or first ("And I Love Her"), it is only the word.
pub fn joining_ands<W: AsRef<str>>(typed: &[W]) -> Vec<bool> {
    let mut joins = false;
    typed
        .iter()
        .map(|word| {
            let and = word.as_ref() == "and";
            joins |= !and;
            and && joins
        })
        .collect()
}

/// A name to match: its words, as positions in the library's word list, and whether it has a
/// sign for an "and" to be found in ([`has_and_sign`]).
#[derive(Clone, Copy)]
pub struct Name<'a> {
    pub words: &'a [u32],
    pub and_sign: bool,
}

/// Scores something whose name is `name` and which also answers to `others` (an artist's or
/// album's words, each with how much they count), against the typed words. `scores[i][w]`
/// is how well typed word `i` matches library word `w`; `ands` is [`joining_ands`] of them.
///
/// An "and" that is none of the words is found in a sign, and scores what it would if the
/// name had the word written out there. Whatever has the word is scored by the word alone.
pub fn rate(scores: &[Vec<f32>], ands: &[bool], name: Name, others: &[(Name, f32)]) -> Option<Match> {
    let mut total = 0.0;
    let mut name_total = 0.0;
    let mut in_name = true;
    // Which of the name's words were what a typed word matched best.
    let mut used = 0u64;
    // Which typed words were found in the name's sign.
    let mut in_sign = 0u64;
    for (nth, typed) in scores.iter().enumerate() {
        let (mut best_name, mut at) = (0.0f32, usize::MAX);
        for (position, &word) in name.words.iter().enumerate() {
            if typed[word as usize] > best_name {
                best_name = typed[word as usize];
                at = position;
            }
        }
        let mut best = best_name;
        for (other, weight) in others {
            for &word in other.words {
                best = best.max(typed[word as usize] * weight);
            }
        }
        if best <= 0.0 && nth < 64 && ands.get(nth) == Some(&true) {
            if name.and_sign {
                (best, best_name) = (1.0, 1.0);
                in_sign |= 1u64 << nth;
            } else {
                best = others.iter().filter(|(other, _)| other.and_sign).map(|(_, weight)| *weight).fold(0.0f32, f32::max);
            }
        }
        if best <= 0.0 {
            return None;
        }
        total += best;
        if best_name > 0.0 {
            name_total += best_name;
            if best_name >= best && at < 64 {
                used |= 1 << at;
            }
        } else {
            in_name = false;
        }
    }
    let typed = scores.len() as f32;
    // The sign is no word of the name's: beside its words, one for each "and" found in it.
    let signs = in_sign.count_ones();
    let words = move || scores.iter().enumerate().filter(move |(nth, _)| *nth >= 64 || in_sign & (1u64 << *nth) == 0).map(|(_, typed)| typed);
    let count = scores.len() - signs as usize;
    // Bonuses for the typed words making up more of the name: all of it, or its start.
    let covered = if name.words.is_empty() { 0.0 } else { (used.count_ones() + signs) as f32 / (name.words.len() + signs as usize) as f32 };
    let in_order = name.words.len() >= count && words().zip(name.words).all(|(typed, &word)| typed[word as usize] >= 0.85);
    let exact = in_order && name.words.len() == count && words().zip(name.words).all(|(typed, &word)| typed[word as usize] >= 1.0);
    let bonus = 0.3 * covered + if exact { 0.5 } else { 0.0 } + if in_order { 0.2 } else { 0.0 };
    // ...which counts for less the shakier the match with the name is.
    let bonus = bonus * name_total / typed;
    Some(Match {
        score: total / typed + bonus,
        name: if in_name { name_total / typed + bonus } else { 0.0 },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_slips() {
        let chars = |text: &str| text.chars().collect::<Vec<char>>();
        assert_eq!(slips(&chars("masie"), &chars("maisie"), 2), 1);
        assert_eq!(slips(&chars("pyscho"), &chars("psycho"), 2), 1);
        assert_eq!(slips(&chars("queen"), &chars("queen"), 1), 0);
        assert_eq!(slips(&chars("abc"), &chars("xyz"), 1), 2);
    }

    /// What something called `name`, by `artist`, scores against `typed`.
    fn rated(typed: &str, name: &str, artist: &str) -> Option<(f32, f32)> {
        let folded = |text: &str| crate::text::fold(text).split_whitespace().map(str::to_string).collect::<Vec<_>>();
        let letters = |word: &String| word.chars().collect::<Vec<char>>();
        let (typed, words, by) = (folded(typed), folded(name), folded(artist));
        let library: Vec<Vec<char>> = words.iter().chain(&by).map(letters).collect();
        let scores: Vec<Vec<f32>> = typed.iter().map(|typed| library.iter().map(|word| likeness(&letters(typed), word)).collect()).collect();
        let places: Vec<u32> = (0..library.len() as u32).collect();
        let (words, by) = places.split_at(words.len());
        let name = Name { words, and_sign: has_and_sign(name) };
        let by = Name { words: by, and_sign: has_and_sign(artist) };
        rate(&scores, &joining_ands(&typed), name, &[(by, 0.9)]).map(|found| (found.score, found.name))
    }

    #[test]
    fn an_and_is_found_in_the_sign_and_scores_as_if_it_were_written() {
        for (typed, signed, written) in [
            ("simon and garfunkel", "Simon & Garfunkel", "Simon and Garfunkel"),
            ("simn and garfunkle", "Simon & Garfunkel", "Simon and Garfunkel"),
            ("simon and", "Simon & Garfunkel", "Simon and Garfunkel"),
            ("hall and oates", "Daryl Hall & John Oates", "Daryl Hall and John Oates"),
            ("florence and the machine", "Florence + The Machine", "Florence and The Machine"),
            ("r and b", "R&B", "R and B"),
        ] {
            let found = rated(typed, signed, "");
            assert!(found.is_some(), "{typed}");
            assert_eq!(found, rated(typed, written, ""), "{typed}");
            // By its artist, with nothing of what was typed in its own name.
            let found = rated(typed, "Low Tide", signed);
            assert!(found.is_some_and(|(_, name)| name == 0.0), "{typed}");
            assert_eq!(found, rated(typed, "Low Tide", written), "{typed}");
        }
        // The sign is the artist's, not the title's: the title alone isn't all that was typed.
        assert_eq!(rated("simon and", "Simon", "Hall & Oates").map(|(_, name)| name), Some(0.0));
    }

    #[test]
    fn an_and_is_only_found_where_there_is_a_sign() {
        assert_eq!(rated("you and me", "Me Before You", ""), None);
        assert_eq!(rated("simon and garfunkel", "Simon, Garfunkel", ""), None);
        // Another word that isn't there is still not there.
        assert_eq!(rated("simon and oates", "Simon & Garfunkel", ""), None);
        assert_eq!(rated("simon or garfunkel", "Simon & Garfunkel", ""), None);
    }

    #[test]
    fn an_and_by_itself_or_typed_first_is_only_the_word() {
        assert_eq!(joining_ands(&["and"]), [false]);
        assert_eq!(joining_ands(&["and", "and"]), [false, false]);
        assert_eq!(joining_ands(&["and", "one"]), [false, false]);
        assert_eq!(joining_ands(&["salt", "and", "stone", "and"]), [false, true, false, true]);
        assert_eq!(rated("and", "Simon & Garfunkel", ""), None);
        assert_eq!(rated("and one", "One & Only", ""), None);
        assert!(rated("and one", "And One", "").is_some());
    }

    /// A name that has the word is scored by the word, sign or no sign.
    #[test]
    fn a_word_that_is_there_scores_as_it_did() {
        for (typed, signed, unsigned) in [
            ("salt and stone", "Salt and Stone & Sand", "Salt and Stone, Sand"),
            ("andy and lucy", "Andy & Lucy", "Andy, Lucy"),
            ("simon garfunkel", "Simon & Garfunkel", "Simon, Garfunkel"),
        ] {
            assert!(rated(typed, unsigned, "").is_some(), "{typed}");
            assert_eq!(rated(typed, signed, ""), rated(typed, unsigned, ""), "{typed}");
        }
    }
}
