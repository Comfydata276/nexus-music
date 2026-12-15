//! The one form of the app's version (I1), shared by `build.rs` (which checks a version given at
//! build time) and the app: three plain numbers, no leading zeros, nothing before or after
//! ("0.41.31"), each fitting the 16 bits a part has in Windows' version resource. The updater
//! compares versions as numbers in this form; anything else it would pass over.

/// The three numbers of `text`, if it is in the form.
pub fn plain(text: &str) -> Option<[u16; 3]> {
    let mut parts = text.split('.');
    let mut numbers = [0u16; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

/// The version the app is built as (I1): the one given at build time (`NEXUS_RELEASE_VERSION`, by
/// `scripts/package-windows --version`) unless it is empty or not given, else `Cargo.toml`'s.
/// `build.rs` makes its choice here, so the app's tests can check the choice itself (I1b).
#[cfg_attr(not(test), allow(dead_code))]
pub fn chosen<'a>(given: Option<&'a str>, cargo: &'a str) -> &'a str {
    match given {
        Some(given) if !given.is_empty() => given,
        _ => cargo,
    }
}
