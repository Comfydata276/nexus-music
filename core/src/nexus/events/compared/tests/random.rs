//! Houses made at random from a fixed seed, with so few songs, artists and names that ties and
//! copies are common: what has to hold in every one of them.

use super::*;

const HOUSES: u64 = 400;

/// SplitMix64: the same houses on every machine.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }

    fn one_in(&mut self, chances: u64) -> bool {
        self.below(chances) == 0
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len() as u64) as usize]
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for last in (1..items.len()).rev() {
            items.swap(last, self.below(last as u64 + 1) as usize);
        }
    }
}

fn random_song(dice: &mut Dice, number: u64) -> Song {
    // "Echo" is two artists, and "the lanes" is a second spelling of one.
    let artists =
        [("ar1", "Aster"), ("ar2", "Birch"), ("ar3", "Echo"), ("ar4", "Echo"), ("ar5", "The Lanes"), ("ar5", "the lanes")];
    let mut song = song(dice.pick(&["One", "Two", "two", "Three", ""]), &[]).id(&format!("s{number}"));
    for _ in 0..1 + dice.below(3) {
        let (id, name) = dice.pick(&artists);
        song.credits.push((id.to_string(), name.to_string()));
    }
    song.artist = song.credits.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>().join(", ");
    if dice.one_in(3) {
        song = song.recording(dice.pick(&["rec-1", "rec-2", ""]));
    }
    if dice.one_in(3) {
        song = song.old_form(dice.pick(&["Aster", "BIRCH", "Echo", "Nobody Knows", "nobody knows", ""]));
    }
    song
}

/// Everybody whose name starts with "Zed" is not compared.
fn random_house(dice: &mut Dice) -> Vec<Who> {
    let songs: Vec<Song> = (0..4 + dice.below(12)).map(|number| random_song(dice, number)).collect();
    let mut everybody = Vec::new();
    for number in 1..=2 + dice.below(7) {
        // Two in every house are compared; of the others some left and some have too few plays.
        let (left, few) = (number > 2 && dice.one_in(5), number > 2 && dice.one_in(5));
        let shown = if left || few {
            format!("Zed {number}")
        } else {
            dice.pick(&["Ada", "ada", "Bea", "bea", "Cal", "Dot", "Eli"]).to_string()
        };
        let offset = *dice.pick(&[Some(600), Some(600), Some(480), Some(-300), None]);
        let mut one = who(number, &shown).at(offset).standing(|standing| standing.in_comparisons = !left);
        let taste = 1 + dice.below(songs.len() as u64) as usize;
        let enough = if few { 20 + dice.below(20) } else { 50 + dice.below(20) };
        for _ in 0..enough {
            let song = dice.pick(&songs[..taste]).clone();
            one = one.heard(1, &song, Some(*dice.pick(&[30_000, 60_000, 60_000, 200_000])));
        }
        for _ in 0..dice.below(6) {
            one = one.heard(1, dice.pick(&songs), *dice.pick(&[None, Some(0), Some(29_999)]));
        }
        for _ in 0..dice.below(9) {
            let near = *dice.pick(&[DECEMBER_1_UTC, JANUARY_1_UTC]) - 20 * HOUR + dice.below(40) * HOUR;
            let recorded = if dice.one_in(3) { None } else { offset };
            one = one.start(dice.pick(&songs), near, recorded, Some(60_000));
        }
        everybody.push(one);
    }
    everybody
}

fn random_houses(mut check: impl FnMut(&mut Dice, Vec<Who>)) {
    let mut dice = Dice(20_261_223);
    for _ in 0..HOUSES {
        let everybody = random_house(&mut dice);
        check(&mut dice, everybody);
    }
}

fn every_answer(everybody: &[Who]) -> BTreeMap<AccountId, Answer> {
    let counted = together(everybody);
    everybody.iter().map(|who| (who.account, counted.answer(who.account))).collect()
}

#[test]
fn whatever_order_people_and_plays_come_in_the_bytes_are_the_same() {
    random_houses(|dice, mut everybody| {
        let before: BTreeMap<_, _> =
            every_answer(&everybody).into_iter().map(|(account, answer)| (account, written(&answer))).collect();
        for _ in 0..2 {
            dice.shuffle(&mut everybody);
            for who in &mut everybody {
                dice.shuffle(&mut who.plays);
            }
            for (account, answer) in every_answer(&everybody) {
                assert_eq!(written(&answer), before[&account]);
            }
        }
    });
}

#[test]
fn what_holds_in_every_answer() {
    // How often each card was there and was left out: a card that is always or never there
    // would mean the houses try nothing.
    let mut there = [0u32; 5];
    let mut ready = 0;
    random_houses(|_, everybody| {
        let counted = together(&everybody);
        let compared: Vec<&Who> = everybody.iter().filter(|who| !who.shown.as_str().starts_with("Zed")).collect();
        assert_eq!(counted.people.len(), compared.len());
        for who in &everybody {
            let answer = counted.answer(who.account);
            let text = written(&answer);
            assert!(!text.contains("Zed"), "somebody who is not compared is named");
            assert!(read_answer(&text).unwrap() == answer);
            let Answer::Ready(cards) = answer else {
                assert!(who.shown.as_str().starts_with("Zed"));
                continue;
            };
            assert!(!who.shown.as_str().starts_with("Zed"));
            ready += 1;
            assert_eq!(cards.people, compared.len() as u64);
            assert!((1..=99).contains(&cards.share_percent));
            assert_eq!(text.matches(r#""person":"#).count(), [cards.shared_artist.is_some(), cards.closest.is_some()].into_iter().filter(|there| *there).count());
            assert!(cards.closest.as_ref().is_none_or(|closest| (1..=99).contains(&closest.percent)));
            assert!(!words::lines(&cards).iter().any(|line| line.text.contains("  ")), "a word is missing");

            if let Some(shared) = &cards.shared_artist {
                // In the first five of both people's own pages.
                let top = |of: &Compared| {
                    of.top.iter().any(|artist| match (&artist.key, &shared.artist_id) {
                        (ArtistKey::Id(id), Some(shared)) => id == shared,
                        (ArtistKey::Name(name), None) => *name == norm_name(&shared.artist),
                        _ => false,
                    })
                };
                let me = counted.people.iter().find(|person| person.account == who.account).unwrap();
                assert!(top(me) && me.top.iter().any(|artist| artist.name == shared.artist));
                assert!(counted.people.iter().any(|other| {
                    other.account != who.account && other.shown == shared.person && top(other)
                }));
            }
            for (count, card) in there.iter_mut().zip([
                cards.top_listener.is_some(),
                cards.shared_artist.is_some(),
                cards.server_song.is_some(),
                cards.only_you.is_some(),
                cards.closest.is_some(),
            ]) {
                *count += u32::from(card);
            }
        }
    });
    println!("{HOUSES} houses, {ready} answers with cards; each card there: {there:?}");
    assert!(there.iter().all(|&count| count > 100), "{there:?} of {ready}");
    assert!(there.iter().filter(|&&count| count < ready).count() >= 3, "{there:?} of {ready}");
}

#[test]
fn two_people_see_the_same_percent_on_card_7() {
    let mut pairs = 0;
    random_houses(|_, everybody| {
        let pair: Vec<Who> = everybody.into_iter().take(2).collect();
        let percents: Vec<Option<u8>> = every_answer(&pair)
            .into_values()
            .map(|answer| match answer {
                Answer::Ready(cards) => cards.closest.map(|closest| closest.percent),
                Answer::None => panic!("two are compared"),
            })
            .collect();
        assert_eq!(percents[0], percents[1]);
        pairs += u32::from(percents[0].is_some());
    });
    assert!(pairs > 100);
}

// ---- Card 7 again, slowly -----------------------------------------------------------------------

/// A fraction in its lowest terms.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Fraction(u128, u128);

impl Fraction {
    fn new(part: u128, whole: u128) -> Self {
        let (mut a, mut b) = (part, whole);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        Self(part / a, whole / a)
    }

    fn plus(self, other: Self) -> Self {
        Self::new(self.0 * other.1 + other.0 * self.1, self.1 * other.1)
    }

    fn less_than(self, other: Self) -> bool {
        self.0 * other.1 < other.0 * self.1
    }
}

/// Card 7 straight from the plays, with nothing of the real one's: its own dates, its own
/// common offset, its own joining of names, and fractions added one play at a time.
fn slow_closest(everybody: &[Who], viewer: &Who) -> Option<(String, u8)> {
    let long_enough = |play: &&Play| play.heard_ms.is_some_and(|heard| heard >= 30_000);
    let local_is_in_december = |at: u64, offset: i16| {
        (DECEMBER_1_UTC as i64..JANUARY_1_UTC as i64).contains(&(at as i64 + i64::from(offset) * 60_000))
    };
    let included: Vec<&Who> = everybody.iter().filter(|who| who.standing.in_comparisons).collect();
    let mut recorded = [(-300i16, 0u32), (480, 0), (600, 0)];
    for play in included.iter().flat_map(|who| &who.plays).filter(long_enough) {
        let Some(offset) = play.started_local.map(|local| local.offset_min) else { continue };
        if local_is_in_december(play.started_at_ms, offset) {
            recorded.iter_mut().find(|(of, _)| *of == offset).unwrap().1 += 1;
        }
    }
    let most = recorded.iter().map(|(_, plays)| *plays).max().unwrap();
    let common = if most == 0 { 0 } else { recorded.iter().find(|(_, plays)| *plays == most).unwrap().0 };

    let people: Vec<(&Who, Vec<&Play>)> = included
        .into_iter()
        .map(|who| {
            let offset = who.usual_offset_min.unwrap_or(common);
            let own = |play: &&Play| play.started_local.map_or(offset, |local| local.offset_min);
            let plays: Vec<&Play> = who
                .plays
                .iter()
                .filter(long_enough)
                .filter(|play| local_is_in_december(play.started_at_ms, own(play)))
                .collect();
            (who, plays)
        })
        .filter(|(_, plays)| plays.len() >= 50)
        .collect();

    let mut ids: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for credit in people.iter().flat_map(|(_, plays)| plays).flat_map(|play| &play.artists) {
        ids.entry(credit.name.trim().to_lowercase()).or_default().insert(&credit.id);
    }
    let shares = |plays: &[&Play]| {
        let mut shares: BTreeMap<String, Fraction> = BTreeMap::new();
        for play in plays {
            let mut artists: BTreeSet<String> = play.artists.iter().map(|credit| format!("id {}", credit.id)).collect();
            let name = play.artist.trim().to_lowercase();
            if artists.is_empty() && !name.is_empty() {
                artists.insert(match ids.get(&name) {
                    Some(ids) if ids.len() == 1 => format!("id {}", ids.first().unwrap()),
                    _ => format!("name {name}"),
                });
            }
            let share = Fraction::new(1, (artists.len().max(1) * plays.len()) as u128);
            for artist in artists {
                let so_far = shares.entry(artist).or_insert(Fraction(0, 1));
                *so_far = so_far.plus(share);
            }
        }
        shares
    };

    let mine = shares(&people.iter().find(|(who, _)| who.account == viewer.account)?.1);
    let mut best: Option<(&Who, Fraction)> = None;
    for (who, plays) in people.iter().filter(|(who, _)| who.account != viewer.account) {
        let mut alike = Fraction(0, 1);
        for (artist, theirs) in shares(plays) {
            if let Some(own) = mine.get(&artist) {
                alike = alike.plus(if own.less_than(theirs) { *own } else { theirs });
            }
        }
        let order = |who: &Who| {
            (who.shown.as_str().to_lowercase(), who.shown.as_str().to_owned(), who.account)
        };
        let better = best.is_none_or(|(than, figure)| {
            figure.less_than(alike) || (figure == alike && order(who) < order(than))
        });
        if better {
            best = Some((*who, alike));
        }
    }
    let (person, alike) = best?;
    if alike.less_than(Fraction(1, 100)) {
        return None;
    }
    let percent = (200 * alike.0 + alike.1) / (2 * alike.1);
    Some((person.shown.as_str().to_owned(), percent.clamp(1, 99) as u8))
}

#[test]
fn card_7_is_the_same_worked_out_slowly() {
    let (mut checked, mut exact_ties) = (0, 0);
    random_houses(|_, everybody| {
        let answers = every_answer(&everybody);
        let mut percents = BTreeMap::new();
        for who in &everybody {
            let quick = match &answers[&who.account] {
                Answer::Ready(cards) => {
                    cards.closest.as_ref().map(|closest| (closest.person.as_str().to_owned(), closest.percent))
                }
                Answer::None => None,
            };
            assert_eq!(quick, slow_closest(&everybody, who));
            if let Some((_, percent)) = quick {
                *percents.entry(percent).or_insert(0) += 1;
                checked += 1;
            }
        }
        exact_ties += u32::from(percents.values().any(|&people| people > 2));
    });
    println!("{checked} closest people the same, {exact_ties} houses where three or more had one percent");
    assert!(checked > 1_000);
}
