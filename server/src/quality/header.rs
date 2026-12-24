//! What an M4A file says of its own sound, read in a few small pieces. An M4A is boxes in boxes;
//! the way goes `moov`, the first `trak` of sound, `mdia`, `minf`, `stbl`, `stsd`, and there the
//! codec's own description: the only place with the true rate and depth of Apple Lossless, and
//! with what an AAC file says of being HE-AAC.
//!
//! The file is anybody's: every size in it is held against the box it is in, a box is never
//! passed without going on in the file, and there is an end to how many pieces are read.

use nexus_core::nexus::quality::Quality;

use super::facts::{MAY_BE_DOUBLED, quality};

/// One piece: more than the way from `moov` to the description takes in an ordinary file.
const PIECE: usize = 4096;
/// The first piece, `moov` wherever it is, and some for files with pictures or other tracks
/// ahead of the sound.
const PIECES: usize = 8;

/// The file cannot be made sense of.
#[derive(Debug, PartialEq, Eq)]
struct Unclear;

/// What is inside a box: from here to there.
#[derive(Debug, Clone, Copy)]
struct Span { from: u64, to: u64 }

struct Found { kind: [u8; 4], inside: Span }

struct File<F> { size: u64, fetch: F, from: u64, piece: Vec<u8>, pieces: usize }

#[derive(Debug, PartialEq, Eq)]
enum Stop<E> { Unclear, Failed(E) }

impl<E> From<Unclear> for Stop<E> {
    fn from(_: Unclear) -> Self { Self::Unclear }
}

/// `size`: of the whole file. `fetch` gives the bytes from a place on, as many as asked for and
/// never past the end. None: the file does not say, or cannot be read.
pub async fn read<E>(size: u64, fetch: impl AsyncFnMut(u64, usize) -> Result<Vec<u8>, E>) -> Result<Option<Quality>, E> {
    let mut file = File { size, fetch, from: 0, piece: Vec::new(), pieces: 0 };
    match file.sound().await {
        Ok(quality) => Ok(Some(quality)),
        Err(Stop::Unclear) => Ok(None),
        Err(Stop::Failed(error)) => Err(error),
    }
}

impl<E, F: AsyncFnMut(u64, usize) -> Result<Vec<u8>, E>> File<F> {
    /// `N` bytes from there, out of the piece at hand or a new one.
    async fn take<const N: usize>(&mut self, from: u64) -> Result<[u8; N], Stop<E>> {
        let end = from.checked_add(N as u64).filter(|end| *end <= self.size).ok_or(Unclear)?;
        if from < self.from || end > self.from + self.piece.len() as u64 {
            if self.pieces == PIECES { return Err(Stop::Unclear); }
            self.pieces += 1;
            let wanted = (self.size - from).min(PIECE as u64) as usize;
            self.piece = (self.fetch)(from, wanted).await.map_err(Stop::Failed)?;
            self.from = from;
            if self.piece.len() < N { return Err(Stop::Unclear); }
        }
        let at = (from - self.from) as usize;
        Ok(self.piece[at..at + N].try_into().expect("so many bytes"))
    }

    /// The box that begins there, and where the next one does.
    async fn next(&mut self, from: u64, to: u64) -> Result<(Found, u64), Stop<E>> {
        let head: [u8; 8] = self.take(from).await?;
        let kind = [head[4], head[5], head[6], head[7]];
        let (size, start) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            // To the end of what it is in.
            0 => (to - from, 8),
            1 => (u64::from_be_bytes(self.take(from + 8).await?), 16),
            size => (u64::from(size), 8),
        };
        let end = from.checked_add(size).filter(|end| size >= start && *end <= to).ok_or(Unclear)?;
        Ok((Found { kind, inside: Span { from: from + start, to: end } }, end))
    }

    async fn find(&mut self, kind: &[u8; 4], within: Span) -> Result<Option<Span>, Stop<E>> {
        let mut at = within.from;
        while at < within.to && within.to - at >= 8 {
            let (found, next) = self.next(at, within.to).await?;
            if found.kind == *kind { return Ok(Some(found.inside)); }
            at = next;
        }
        Ok(None)
    }

    async fn need(&mut self, kind: &[u8; 4], within: Span) -> Result<Span, Stop<E>> {
        self.find(kind, within).await?.ok_or(Stop::Unclear)
    }

    async fn sound(&mut self) -> Result<Quality, Stop<E>> {
        let moov = self.need(b"moov", Span { from: 0, to: self.size }).await?;
        let mut at = moov.from;
        while at < moov.to {
            let (track, next) = self.next(at, moov.to).await?;
            at = next;
            if track.kind != *b"trak" { continue; }
            let Some(media) = self.find(b"mdia", track.inside).await? else { continue; };
            let Some(handler) = self.find(b"hdlr", media).await? else { continue; };
            let kind: [u8; 12] = self.within(handler, 0).await?;
            if kind[8..] != *b"soun" { continue; }
            let info = self.need(b"minf", media).await?;
            let table = self.need(b"stbl", info).await?;
            let list = self.need(b"stsd", table).await?;
            return self.described(list).await;
        }
        Err(Stop::Unclear)
    }

    /// `N` bytes at a place inside a box, which has to have them.
    async fn within<const N: usize>(&mut self, span: Span, at: u64) -> Result<[u8; N], Stop<E>> {
        if span.to - span.from < at + N as u64 { return Err(Stop::Unclear); }
        self.take(span.from + at).await
    }

    /// The first description of the list.
    async fn described(&mut self, list: Span) -> Result<Quality, Stop<E>> {
        if list.to - list.from < 8 { return Err(Stop::Unclear); }
        let (entry, _) = self.next(list.from + 8, list.to).await?;
        let fixed: [u8; 28] = self.within(entry.inside, 0).await?;
        // QuickTime's own versions have more before the boxes begin.
        let more = match u16::from_be_bytes([fixed[8], fixed[9]]) { 0 => 0, 1 => 16, 2 => 36, _ => return Err(Stop::Unclear) };
        let outer = u32::from(u16::from_be_bytes([fixed[24], fixed[25]]));
        let inside = Span { from: entry.inside.from + 28 + more, to: entry.inside.to };
        if inside.from > inside.to { return Err(Stop::Unclear); }
        match &entry.kind {
            b"alac" => {
                let own = self.own(b"alac", inside).await?;
                Ok(alac(&self.within(own, 4).await?)?)
            }
            b"mp4a" => {
                let own = self.own(b"esds", inside).await?;
                let length = (own.to - own.from).min(128);
                let mut bytes = Vec::with_capacity(128);
                for at in 4..length { bytes.push(self.within::<1>(own, at).await?[0]); }
                Ok(mpeg4(&bytes, outer)?)
            }
            b"fLaC" => {
                let own = self.own(b"dfLa", inside).await?;
                Ok(flac(&self.within(own, 4).await?)?)
            }
            b"Opus" => Ok(quality("Opus", Some(48_000), None, Some(false))),
            _ => Err(Stop::Unclear),
        }
    }

    /// The codec's own box: beside the rest, or in QuickTime's wrapping.
    async fn own(&mut self, kind: &[u8; 4], within: Span) -> Result<Span, Stop<E>> {
        if let Some(found) = self.find(kind, within).await? { return Ok(found); }
        let wrapped = self.need(b"wave", within).await?;
        self.need(kind, wrapped).await
    }
}

fn rate(hz: u32) -> Result<u32, Unclear> {
    if (1_000..=1_000_000).contains(&hz) { Ok(hz) } else { Err(Unclear) }
}

/// Apple's 24 bytes: bits in the sixth, the rate in the last four.
fn alac(own: &[u8; 24]) -> Result<Quality, Unclear> {
    let hz = rate(u32::from_be_bytes([own[20], own[21], own[22], own[23]]))?;
    let bits = Some(own[5]).filter(|bits| matches!(bits, 16 | 20 | 24 | 32)).ok_or(Unclear)?;
    Ok(quality("ALAC", Some(hz), Some(bits), Some(true)))
}

/// The head of the block, then FLAC's STREAMINFO: 20 bits of rate, 3 of channels, 5 of depth.
fn flac(own: &[u8; 22]) -> Result<Quality, Unclear> {
    if own[0] & 0x7f != 0 { return Err(Unclear); }
    let info = &own[4..];
    let hz = rate(u32::from_be_bytes([0, info[10], info[11], info[12]]) >> 4)?;
    let bits = ((info[12] & 1) << 4 | info[13] >> 4) + 1;
    if bits < 4 { return Err(Unclear); }
    Ok(quality("FLAC", Some(hz), Some(bits), Some(true)))
}

/// The descriptions inside `esds`, each in the one before: which kind of sound, then how it is made.
fn mpeg4(bytes: &[u8], outer: u32) -> Result<Quality, Unclear> {
    let stream = part(bytes, 3)?;
    let flags = *stream.get(2).ok_or(Unclear)?;
    let mut skip = 3;
    if flags & 0x80 != 0 { skip += 2; }
    if flags & 0x40 != 0 { skip += 1 + usize::from(*stream.get(skip).ok_or(Unclear)?); }
    if flags & 0x20 != 0 { skip += 2; }
    let decoder = part(stream.get(skip..).ok_or(Unclear)?, 4)?;
    match decoder.first().ok_or(Unclear)? {
        0x40 | 0x66..=0x68 => aac(part(decoder.get(13..).ok_or(Unclear)?, 5)?),
        // An MP3 inside. Its rates all fit the outer box.
        0x69 | 0x6b => Ok(quality("MP3", rate(outer).ok(), None, Some(false))),
        _ => Err(Unclear),
    }
}

/// What a description of this kind holds, if the next one is of it: a length of up to four
/// bytes, seven bits in each. The last ones may be cut short by where we stopped reading.
fn part(bytes: &[u8], tag: u8) -> Result<&[u8], Unclear> {
    if bytes.first() != Some(&tag) { return Err(Unclear); }
    let (mut length, mut at) = (0usize, 1);
    loop {
        let byte = *bytes.get(at).filter(|_| at <= 4).ok_or(Unclear)?;
        length = length << 7 | usize::from(byte & 0x7f);
        at += 1;
        if byte & 0x80 == 0 { break; }
    }
    let rest = &bytes[at..];
    Ok(&rest[..length.min(rest.len())])
}

struct Bits<'a> { bytes: &'a [u8], at: usize }

impl Bits<'_> {
    fn take(&mut self, count: usize) -> Result<u32, Unclear> {
        let mut value = 0;
        for _ in 0..count {
            let byte = self.bytes.get(self.at / 8).ok_or(Unclear)?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Ok(value)
    }

    fn kind(&mut self) -> Result<u32, Unclear> {
        Ok(match self.take(5)? { 31 => 32 + self.take(6)?, kind => kind })
    }

    fn rate(&mut self) -> Result<u32, Unclear> {
        const RATES: [u32; 13] = [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];
        match self.take(4)? {
            15 => rate(self.take(24)?),
            place => RATES.get(place as usize).copied().ok_or(Unclear),
        }
    }
}

/// AAC. HE-AAC plays at double the rate it is written in; it says so ahead of everything (kinds
/// 5 and 29), or behind it, or not at all. What does not say and may be it, gets no rate.
fn aac(config: &[u8]) -> Result<Quality, Unclear> {
    let mut bits = Bits { bytes: config, at: 0 };
    let kind = bits.kind()?;
    let base = bits.rate()?;
    let channels = bits.take(4)?;
    let known = |hz| quality("AAC", hz, None, Some(false));
    match kind {
        5 | 29 => Ok(known(Some(bits.rate()?))),
        1..=4 => {
            let said = if channels == 0 { None } else { doubled(&mut bits).unwrap_or(None) };
            Ok(known(match said {
                Some(Some(double)) => Some(double),
                Some(None) => Some(base),
                None => Some(base).filter(|hz| *hz > MAY_BE_DOUBLED),
            }))
        }
        // xHE-AAC: lossy, and more is in it than is read here.
        42 => Ok(known(None)),
        _ => Err(Unclear),
    }
}

/// What is said behind the plain part: nothing, "it is not", or the rate it plays at.
fn doubled(bits: &mut Bits<'_>) -> Result<Option<Option<u32>>, Unclear> {
    bits.take(1)?;
    if bits.take(1)? == 1 { bits.take(14)?; }
    bits.take(1)?;
    if bits.take(11)? != 0x2b7 || bits.kind()? != 5 { return Ok(None); }
    if bits.take(1)? == 0 { return Ok(Some(None)); }
    Ok(Some(Some(bits.rate()?)))
}

#[cfg(test)]
pub(super) mod tests;
