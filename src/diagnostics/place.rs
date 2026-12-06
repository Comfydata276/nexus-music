//! C54: where a panic outside the app's own listed files was, kept on this PC only.
//!
//! The crash log's fault line says only "panic at other:429" for a file outside diagnostics'
//! list (a dependency, Rust's standard library, the shared library, or an app file not on the
//! list), which cannot be found. Beside it the hook writes one more line naming the crate,
//! its version and the file's path inside that crate, the line, and the panic's words with
//! anything that could be the person's (paths, addresses, names, song titles) replaced by "…".
//! Never an absolute path: a user or machine name lives in the part before the crate.

/// The place, as written after the time: `in <crate> <version> <path in the crate>:<line>:
/// <words>`. `app_root` is the app's compile-time folder; `app_version` stands for the app and
/// the shared library (built together); `rust_version` for the standard library.
pub(super) fn describe(path: &str, line: u32, message: &str, app_root: &str, app_version: &str, rust_version: &str) -> String {
    format!("in {}:{line}: {}", crate_and_file(path, app_root, app_version, rust_version), words(message))
}

fn crate_and_file(path: &str, app_root: &str, app_version: &str, rust_version: &str) -> String {
    let path = path.replace('\\', "/");
    let root = app_root.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let segments = path.split('/').filter(|part| !part.is_empty() && *part != ".").collect::<Vec<_>>();
    // Rust's standard library: /rustc/<commit>/library/<crate>/..., or a toolchain's own copy
    // (.../rustlib/src/rust/library/<crate>/...).
    if let Some(at) = segments.windows(2).position(|pair| pair[0] == "library" && is_std(pair[1]))
        && (path.starts_with("/rustc/") || segments[..at].ends_with(&["rust"]))
    {
        return format!("{} {rust_version} {}", segments[at + 1], segments[at + 2..].join("/"));
    }
    // The app and the shared library: relative to the workspace, or under its folder.
    let inside = if !root.is_empty() && path.starts_with(&format!("{root}/")) {
        Some(&path[root.len() + 1..])
    } else if !path.starts_with('/') && !path.contains(':') {
        Some(path.as_str())
    } else {
        None
    };
    if let Some(inside) = inside {
        if let Some(rest) = inside.strip_prefix("core/") {
            return format!("nexus-core {app_version} {rest}");
        }
        if inside.starts_with("src/") || inside.starts_with("tests/") || inside.starts_with("examples/") {
            return format!("nexus-music {app_version} {inside}");
        }
    }
    // A dependency from a registry or a vendored copy: the last folder named <crate>-<version>.
    if let Some(at) = segments.iter().rposition(|part| crate_folder(part).is_some()) {
        let (name, version) = crate_folder(segments[at]).unwrap_or_default();
        return format!("{name} {version} {}", segments[at + 1..].join("/"));
    }
    // Nothing known: the file's own name only, never the folders it sits in.
    format!("an unknown crate {}", segments.last().copied().unwrap_or("?"))
}

fn is_std(name: &str) -> bool {
    matches!(name, "core" | "alloc" | "std" | "proc_macro" | "test" | "panic_unwind" | "panic_abort" | "unwind" | "backtrace" | "stdarch" | "portable-simd")
}

/// `i-slint-core-1.19.1` is `("i-slint-core", "1.19.1")`: the first dash that a version follows.
fn crate_folder(folder: &str) -> Option<(&str, &str)> {
    folder.match_indices('-').map(|(at, _)| (&folder[..at], &folder[at + 1..]))
        .find(|(name, version)| !name.is_empty() && is_version(version))
}

fn is_version(text: &str) -> bool {
    let core = text.split(['-', '+']).next().unwrap_or_default();
    let parts = core.split('.').collect::<Vec<_>>();
    parts.len() == 3 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// The panic's words, first line only, keeping only what cannot be the person's: words from
/// Rust's own panic messages, plain numbers, and a few known code spans; every other word,
/// quoted text or code span becomes "…". At most 200 characters.
fn words(message: &str) -> String {
    let first = message.lines().next().unwrap_or_default();
    let mut out = String::new();
    let mut hidden = false;
    let push = |piece: &str, out: &mut String, hidden: &mut bool| {
        if piece == "…" {
            if *hidden { return; }
            *hidden = true;
        } else {
            *hidden = false;
        }
        if !out.is_empty() { out.push(' '); }
        out.push_str(piece);
    };
    let mut rest = first;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() { break; }
        // Quoted text and code spans are taken whole, whatever spaces they hold.
        let opener = rest.chars().next().unwrap_or(' ');
        if matches!(opener, '\'' | '"' | '`') {
            let inner = &rest[1..];
            let (span, after) = match inner.find(opener) {
                Some(end) => (&inner[..end], &inner[end + 1..]),
                None => (inner, ""),
            };
            // Punctuation right after it (a colon, a comma) stays with it.
            let tail_len = after.find(|c: char| !c.is_ascii_punctuation() || matches!(c, '\'' | '"' | '`')).unwrap_or(after.len());
            let tail = &after[..tail_len];
            if opener == '`' && KNOWN_SPANS.contains(&span) {
                push(&format!("`{span}`{tail}"), &mut out, &mut hidden);
            } else if tail.is_empty() {
                push("…", &mut out, &mut hidden);
            } else {
                push(&format!("…{tail}"), &mut out, &mut hidden);
            }
            rest = &after[tail.len()..];
            continue;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..end];
        rest = &rest[end..];
        push(if kept(token) { token } else { "…" }, &mut out, &mut hidden);
    }
    if out.chars().count() > 200 {
        out = out.chars().take(199).collect::<String>() + "…";
    }
    if out.is_empty() { "no words".into() } else { out }
}

/// A token is kept when, without its surrounding punctuation, it is a plain number of at most
/// six digits or a word of Rust's own panic messages.
fn kept(token: &str) -> bool {
    let lead = |c: char| matches!(c, '(' | '[' | '{' | '<');
    let trail = |c: char| matches!(c, ')' | ']' | '}' | '>' | ',' | '.' | ':' | ';' | '!' | '?');
    let core = token.trim_start_matches(lead).trim_end_matches(trail);
    if core.is_empty() {
        return token.chars().all(|c| lead(c) || trail(c) || matches!(c, '=' | '<' | '>' | '!' | '-' | '+' | '*' | '/' | '%' | '&' | '|'));
    }
    if core.len() <= 6 && core.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if matches!(core, "==" | "!=" | "<=" | ">=" | "<" | ">" | "&&" | "||" | "+" | "-" | "*" | "/" | "%") {
        return true;
    }
    let lower = core.to_ascii_lowercase();
    VOCABULARY.contains(&lower.as_str())
}

const KNOWN_SPANS: &[&str] = &[
    "Option::unwrap()", "Option::expect()", "Result::unwrap()", "Result::expect()", "Result::unwrap_err()",
    "Result::expect_err()", "None", "Err", "Ok", "Some", "left == right", "left != right", "left matches right",
];

/// Words of Rust's standard panic messages and of the common ones of the app's dependencies,
/// in lower case. None of them names a person, a place or a song.
const VOCABULARY: &[&str] = &[
    "a", "access", "acquire", "add", "adding", "after", "already", "an", "and", "are", "arithmetic", "assertion",
    "at", "attempt", "be", "begin", "but", "by", "byte", "bytes", "calculate", "called", "cannot", "capacity",
    "cell", "char", "boundary", "closed", "code", "convert", "could", "current", "data", "deadlock", "destroyed",
    "destruction", "digit", "disconnected", "divide", "divisor", "does", "double", "duration", "durations",
    "during", "empty", "end", "ends", "entered", "err", "error", "event", "exist", "explicit", "failed", "false",
    "float", "for", "from", "from_digit", "handle", "has", "high", "i", "implemented", "in", "index", "inside",
    "insertion", "internal", "into", "invalid", "is", "it", "j", "k", "key", "left", "len", "length", "local",
    "lock", "loop", "main", "message", "maximum", "may", "multiply", "mutably", "mutex", "n", "negate", "negative", "no",
    "none", "not", "of", "ok", "on", "only", "option", "or", "out", "overflow", "panic", "panicked", "poison",
    "poisoned", "poisonerror", "radix", "range", "receiver", "recursively", "refcell", "remainder", "removal",
    "remove", "result", "right", "running", "rwlock", "seconds", "self", "send", "sender", "should", "shift",
    "slice", "slicing", "some", "spawn", "start", "starts", "step", "storage", "str", "string", "subtract",
    "subtracting", "swap", "swap_remove", "than", "the", "thread", "time", "timer", "to", "too", "true", "unwrap",
    "unreachable", "utf", "valid", "value", "was", "when", "while", "window", "with", "without", "x", "y", "yet",
    "zero", "big", "small", "bounds", "non", "exceeded", "limit", "this", "that", "there", "which", "its",
    "borrowed", "borrow", "mutable", "immutable", "reentrant", "init", "initialized", "uninitialized",
    "once", "twice", "dropped", "drop", "use", "used", "before", "set", "get", "called_once", "expect", "unwrap_err",
    "event_loop", "eventloop", "backend", "platform", "renderer", "surface", "context", "component", "property",
    "callback", "binding", "model", "row", "rows", "column", "item", "items", "count", "size", "width", "height",
    "pixel", "pixels", "buffer", "frame", "device", "audio", "stream", "sample", "rate", "channel", "channels",
    "socket", "connection", "timeout", "timed", "file", "path", "directory", "permission", "denied", "found",
    "os", "kind", "notfound", "permissiondenied", "brokenpipe", "wouldblock", "interrupted", "other", "unexpectedeof",
];

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/home/someone/projects/nexus-music";

    fn place(path: &str) -> String {
        crate_and_file(path, ROOT, "0.41.22", "1.100.0")
    }

    #[test]
    fn a_place_names_the_crate_its_version_and_the_path_inside_it_never_the_folders_before() {
        assert_eq!(place("/rustc/0ef1bc386059596dada8fb65b50425aab2ea637a/library/core/src/iter/adapters/step_by.rs"),
            "core 1.100.0 src/iter/adapters/step_by.rs");
        assert_eq!(place("C:\\Users\\Wren Example\\.rustup\\toolchains\\stable\\lib\\rustlib\\src\\rust\\library\\std\\src\\thread\\local.rs"),
            "std 1.100.0 src/thread/local.rs");
        assert_eq!(place("/home/someone/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/i-slint-core-1.19.1/window.rs"),
            "i-slint-core 1.19.1 window.rs");
        assert_eq!(place("C:\\Users\\Wren Example\\.cargo\\registry\\src\\index.crates.io-1949cf8c6b5b557f\\winit-0.30.12\\src\\platform_impl\\windows\\event_loop.rs"),
            "winit 0.30.12 src/platform_impl/windows/event_loop.rs");
        assert_eq!(place("/home/someone/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/windows-sys-0.59.0-rc.1/src/lib.rs"),
            "windows-sys 0.59.0-rc.1 src/lib.rs");
        assert_eq!(place("core/src/link/live.rs"), "nexus-core 0.41.22 src/link/live.rs");
        assert_eq!(place(&format!("{ROOT}/core/src/nexus/client.rs")), "nexus-core 0.41.22 src/nexus/client.rs");
        assert_eq!(place("src/nexus/signin.rs"), "nexus-music 0.41.22 src/nexus/signin.rs");
        assert_eq!(place("/home/wren/secret-place/thing.rs"), "an unknown crate thing.rs");
        for path in ["/home/someone/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/i-slint-core-1.19.1/window.rs",
                     "C:\\Users\\Wren Example\\.cargo\\registry\\src\\x\\winit-0.30.12\\src\\lib.rs", "/home/wren/secret-place/thing.rs"] {
            let said = place(path);
            for private in ["someone", "Wren", "Users", "home", ".cargo", "registry", "secret-place"] {
                assert!(!said.contains(private), "{said:?} carries {private:?}");
            }
        }
    }

    #[test]
    fn the_words_keep_rusts_own_and_hide_whatever_could_be_the_persons() {
        assert_eq!(words("index out of bounds: the len is 3 but the index is 5"), "index out of bounds: the len is 3 but the index is 5");
        assert_eq!(words("called `Option::unwrap()` on a `None` value"), "called `Option::unwrap()` on a `None` value");
        assert_eq!(words("assertion failed: step != 0"), "assertion failed: step != 0");
        assert_eq!(words("RefCell already borrowed"), "RefCell already borrowed");
        assert_eq!(words("cannot access a Thread Local Storage value during or after destruction: AccessError"),
            "cannot access a Thread Local Storage value during or after destruction: …");
        assert_eq!(words("byte index 99 is out of bounds of `Paper Satellites`"), "byte index 99 is out of bounds of …");
        assert_eq!(words("end byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3 of string)"),
            "end byte index 2 is not a char boundary; it is inside … (bytes … of string)");
        assert_eq!(words("called `Result::unwrap()` on an `Err` value: Os { code: 2, kind: NotFound, message: \"C:\\\\Users\\\\Wren\\\\Music\\\\Paper Satellites.flac\" }"),
            "called `Result::unwrap()` on an `Err` value: Os { code: 2, kind: NotFound, message: … }");
        assert_eq!(words("no song Paper Satellites for wren@example.org at https://music.example.org:4533/rest"), "no … for … at …");
        assert_eq!(words("assertion `left == right` failed\n  left: \"Wren\"\n right: \"Gannet\""), "assertion `left == right` failed");
        let said = words("lost Wren 192.168.1.20 C:\\Users\\Wren 4533 nxs_fake_0123456789 岬 🪁 1234567");
        for private in ["Wren", "192", "Users", "nxs_", "岬", "🪁", "1234567"] {
            assert!(!said.contains(private), "{said:?} carries {private:?}");
        }
        assert!(words(&"overflow ".repeat(80)).chars().count() <= 200);
    }
}
