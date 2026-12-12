//! FTS narrows the work. A hit must still match a short run of real words.
use std::{collections::HashSet, path::Path, time::Instant};

use nexus_core::{nexus::{events::clean_display_text, lyrics::{self, Answer, Hit}}, search::slips};
use rusqlite::{Connection, Error, Result};

use super::index;

const CANDIDATES: usize = 64;

fn in_time(deadline: Instant) -> Result<()> {
    if Instant::now() < deadline { Ok(()) } else { Err(Error::InvalidQuery) }
}

fn one_slip(typed: &str, found: &str) -> bool {
    // The query has at most 200 characters. Never allocate a distance matrix
    // for an arbitrarily long word or compare every short article fuzzily.
    if found.len() > 4 * (lyrics::MAX_CHARS + 1) || typed.chars().count() < 4 { return false; }
    slips(&typed.chars().collect::<Vec<_>>(), &found.chars().collect::<Vec<_>>(), 1) == 1
}

fn score(query: &[String], window: &[(String, usize)]) -> Option<(usize, usize)> {
    // One occurrence per typed word. Save the final prefix until exact words
    // have taken their places. A typo can use only a remaining occurrence.
    let mut places = [0; lyrics::MAX_WORDS];
    let mut used = 0u16;
    let mut typo = None;
    let mut prefix = false;
    for (j, word) in query.iter().enumerate() {
        let found = window.iter().enumerate().position(|(i, (w, _))| used & (1 << i) == 0
            && (word == w || (j + 1 == query.len() && w.starts_with(word))));
        if let Some(i) = found {
            prefix |= window[i].0 != *word;
            places[j] = i;
            used |= 1 << i;
        } else if typo.replace(j).is_some() {
            return None;
        }
    }
    if let Some(j) = typo {
        places[j] = window.iter().enumerate().position(|(i, (w, _))| used & (1 << i) == 0 && one_slip(&query[j], w))?;
    }
    let places = &places[..query.len()];
    let first = *places.iter().min()?;
    let gap = *places.iter().max()? + 1 - first - places.len();
    let penalty = usize::from(!places.is_sorted()) * 16 + usize::from(typo.is_some()) * 8
        + gap * 3 + usize::from(prefix) * 2;
    Some((penalty, window[first].1))
}

fn best(query: &[String], body: &str, deadline: Instant) -> Result<Option<(usize, Option<String>)>> {
    let lines: Vec<_> = body.lines().collect();
    let mut tokens = Vec::new();
    for (number, line) in lines.iter().enumerate() {
        if number % 64 == 0 { in_time(deadline)?; }
        tokens.extend(lyrics::words(line).into_iter().map(|w| (w, number)));
    }
    let mut best = None;
    for lo in 0..tokens.len() {
        if lo % 64 == 0 { in_time(deadline)?; }
        let window = &tokens[lo..tokens.len().min(lo + query.len() + 2)];
        if window.len() < query.len() { break; }
        if let Some(found) = score(query, window)
            && best.is_none_or(|prior| found < prior)
        {
            best = Some(found);
            if found.0 == 0 { break; }
        }
    }
    Ok(best.map(|(rank, line)| {
        let text = clean_display_text(lines[line]);
        let snippet = (!text.is_empty() && text.chars().count() <= lyrics::LINE_CHARS).then_some(text);
        (rank, snippet)
    }))
}

// Only generated alphanumeric tokens enter FTS syntax. The entire expression
// is still a bound parameter. A one- or two-character ending is checked in Rust.
fn near(query: &[String], omit: Option<usize>) -> String {
    let mut terms = Vec::new();
    for (j, word) in query.iter().enumerate() {
        if omit == Some(j) { continue; }
        let prefix = j + 1 == query.len() && word.chars().count() >= 3;
        terms.push(format!("\"{word}\"{}", if prefix { "*" } else { "" }));
    }
    if terms.len() == 1 { terms.remove(0) } else { format!("NEAR({}, {})", terms.join(" "), query.len()) }
}

struct Search<'a> {
    db: &'a Connection,
    query: &'a [String],
    deadline: Instant,
    seen: HashSet<i64>,
    hits: Vec<(usize, Hit)>,
}

impl Search<'_> {
    fn pass(&mut self, expression: &str) -> Result<bool> {
        in_time(self.deadline)?;
        let mut statement = self.db.prepare(
            "SELECT s.rowid,s.id,s.body FROM matches JOIN songs s ON s.rowid=matches.rowid
             WHERE matches MATCH ?1 LIMIT ?2")?;
        let mut rows = statement.query(rusqlite::params![expression, CANDIDATES as i64])?;
        while let Some(row) = rows.next()? {
            if !self.seen.insert(row.get(0)?) { continue; }
            let body: String = row.get(2)?;
            if let Some((rank, line)) = best(self.query, &body, self.deadline)? {
                self.hits.push((rank, Hit { id: row.get(1)?, line }));
            }
            if self.seen.len() >= CANDIDATES { break; }
        }
        Ok(!self.hits.is_empty() || self.seen.len() >= CANDIDATES)
    }

    fn collect(&mut self) -> Result<()> {
        let q = self.query;
        let last = q.len() - 1;
        let prefix = q[last].chars().count() >= 3;
        if self.pass(&format!("\"{}\"{}", q.join(" "), if prefix { "*" } else { "" }))?
            || self.pass(&near(q, None))? { return Ok(()); }
        if !prefix && self.pass(&format!("\"{}\"", q[..last].join(" ")))? { return Ok(()); }

        // A common neighbour can fill the candidate budget before the song
        // with the rare misspelt word. Try corrections from the index first.
        if q.len() == 2 {
            self.db.execute_batch("CREATE VIRTUAL TABLE temp.vocab USING fts5vocab(main,matches,'row')")?;
            for (j, word) in q.iter().enumerate() {
                if word.chars().count() < 5 || self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM vocab WHERE term=?1)", [word], |r| r.get::<_, bool>(0))? { continue; }
                let start: String = word.chars().take(2).collect();
                let mut stmt = self.db.prepare("SELECT term FROM vocab WHERE term>=?1 AND term<?2 LIMIT 1024")?;
                let mut rows = stmt.query([&start, &format!("{start}\u{10ffff}")])?;
                let mut tried = 0;
                while let Some(row) = rows.next()? {
                    in_time(self.deadline)?;
                    let term: String = row.get(0)?;
                    if !one_slip(word, &term) || !term.chars().all(char::is_alphanumeric) { continue; }
                    let mut corrected = q.to_vec();
                    corrected[j] = term;
                    if self.pass(&near(&corrected, None))? { return Ok(()); }
                    tried += 1;
                    if tried == 8 { break; }
                }
            }
        }
        let mut order: Vec<_> = (0..q.len()).filter(|&j| q[j].chars().count() >= 4).collect();
        order.sort_by_key(|&j| std::cmp::Reverse(q[j].len()));
        for j in order {
            if self.pass(&near(q, Some(j)))? { break; }
        }
        Ok(())
    }
}

pub fn find(dir: &Path, source: &str, words: &str, deadline: Instant) -> Result<Answer> {
    let Some(query) = lyrics::query_words(words) else { return Ok(Answer::default()); };
    in_time(deadline)?;
    let mut db = index::reader(dir, source)?;
    db.progress_handler(1000, Some(move || Instant::now() >= deadline))?;
    let mut search = Search { db: &db, query: &query, deadline, seen: HashSet::new(), hits: Vec::new() };
    search.collect()?;
    in_time(deadline)?;
    search.hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
    Ok(Answer { hits: search.hits.into_iter().take(lyrics::MAX_HITS).map(|(_, hit)| hit).collect() })
}
