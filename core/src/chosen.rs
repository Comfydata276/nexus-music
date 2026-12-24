//! The rows chosen in a list that changes by itself, as the list of requests does: the keyboard
//! and the selection stay on what they were on, not on a place.

use std::collections::BTreeSet;

/// Which rows of a list a person has chosen, and which one the keyboard is on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    /// The row the keyboard is on.
    pub cursor: Option<usize>,
    /// Where a selection made with Shift starts.
    pub anchor: Option<usize>,
    pub rows: BTreeSet<usize>,
}

impl Chosen {
    /// The same after an update: each on the thing it was on (`old` and `new` name what the
    /// rows are of), wherever its row is now. If that row has gone, the keyboard's is the nearest
    /// one below it that is still there, else the nearest above, and it is chosen if the one
    /// that went was.
    pub fn follow<S: AsRef<str>>(&self, old: &[S], new: &[S]) -> Self {
        let place = |row: usize| new.iter().position(|name| name.as_ref() == old[row].as_ref());
        let near = |row: usize| {
            if row >= old.len() { return None; }
            (row..old.len()).find_map(place).or_else(|| (0..row).rev().find_map(place))
        };
        let cursor = self.cursor.and_then(near);
        let mut rows: BTreeSet<usize> = self.rows.iter().filter(|row| **row < old.len()).filter_map(|row| place(*row)).collect();
        rows.extend(cursor.filter(|_| self.cursor.is_some_and(|row| self.rows.contains(&row))));
        Self { cursor, anchor: self.anchor.and_then(near), rows }
    }
}

/// The person's place in the rows, kept through the updates of one visit: through one that has
/// no rows at all too (it cannot be reached for a moment).
#[derive(Debug, Default)]
pub struct Place {
    rows: Vec<String>,
    chosen: Chosen,
}

impl Place {
    /// What is on screen before an update. No rows: what was there before them holds.
    pub fn before(&mut self, rows: Vec<String>, chosen: Chosen) {
        if !rows.is_empty() {
            (self.rows, self.chosen) = (rows, chosen);
        }
    }

    /// What is chosen among the rows of the update.
    pub fn after(&self, rows: &[String]) -> Chosen {
        self.chosen.follow(&self.rows, rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(cursor: usize) -> Chosen {
        Chosen { cursor: Some(cursor), anchor: Some(cursor), rows: [cursor].into() }
    }

    /// C99: going down the rows with the arrow keys, while a download moves or a request is
    /// confirmed: the keyboard stays on its request, not on its place.
    #[test]
    fn the_keyboard_stays_on_its_request_through_an_update() {
        let old = ["d", "c", "b", "a"];
        for (new, from, to) in [
            (vec!["d", "c", "b", "a"], 2, 2),
            (vec!["e", "d", "c", "b", "a"], 2, 3),
            (vec!["f", "e", "d", "c", "b", "a", "z"], 0, 2),
            (vec!["d", "b", "a"], 2, 1),
            (vec!["b", "d", "c", "a"], 2, 0),
            // Gone: the nearest below it that is still there, else the nearest above.
            (vec!["d", "c", "a"], 2, 2),
            (vec!["d", "c"], 2, 1),
            (vec!["e", "d"], 2, 1),
            (vec!["e", "d", "c", "b"], 3, 3),
        ] {
            assert_eq!(at(from).follow(&old, &new), at(to), "{from} in {new:?}");
        }
        assert_eq!(at(2).follow(&old, &["y", "z"]), Chosen::default(), "nothing of it is left");
        assert_eq!(Chosen::default().follow(&old, &old), Chosen::default(), "on no row before, on none after");
        assert_eq!(at(9).follow(&old, &old), Chosen::default());
    }

    #[test]
    fn the_place_is_kept_through_an_update_without_rows() {
        let rows = |list: &[&str]| list.iter().map(|album| album.to_string()).collect::<Vec<_>>();
        let mut place = Place::default();
        assert_eq!(place.after(&rows(&["a"])), Chosen::default());
        place.before(rows(&["c", "b", "a"]), at(1));
        assert_eq!(place.after(&[]), Chosen::default());
        place.before(Vec::new(), Chosen::default());
        assert_eq!(place.after(&rows(&["d", "c", "b", "a"])), at(2));
    }

    /// Several rows chosen with Shift or Ctrl: each with its request. One that went takes none
    /// in its place, but the row the keyboard went on to is chosen as the one before it was.
    #[test]
    fn several_rows_chosen_stay_chosen_with_their_requests() {
        let old = ["d", "c", "b", "a"];
        let chosen = Chosen { cursor: Some(2), anchor: Some(0), rows: [0, 1, 2].into() };
        assert_eq!(chosen.follow(&old, &["e", "d", "c", "b", "a"]), Chosen { cursor: Some(3), anchor: Some(1), rows: [1, 2, 3].into() });
        assert_eq!(chosen.follow(&old, &["d", "b", "a"]), Chosen { cursor: Some(1), anchor: Some(0), rows: [0, 1].into() });
        assert_eq!(chosen.follow(&old, &["d", "c", "a"]), Chosen { cursor: Some(2), anchor: Some(0), rows: [0, 1, 2].into() });
        let other = Chosen { cursor: Some(3), anchor: Some(3), rows: [0].into() };
        assert_eq!(other.follow(&old, &["d", "c", "b"]), Chosen { cursor: Some(2), anchor: Some(2), rows: [0].into() }, "the keyboard's row was not chosen");
    }
}
