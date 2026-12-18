//! A server's address as a person types it, and how it's tidied into the music server's
//! base URL (the PC's sign-in and its calls to the music server use it).

/// Tidies what the user typed into a base URL: adds a scheme (in small letters), drops
/// trailing slashes and any `/app/...` path copied from the browser's address bar, and the
/// `/rest` the API lives under. Only the path after the server's name and port is tidied, so
/// a server named `rest` or `app` keeps its name.
pub fn normalize_server_url(input: &str) -> String {
    let typed = input.trim();
    if typed.is_empty() {
        return String::new();
    }
    let (scheme, rest) = match typed.split_once("://") {
        // "HTTP://" and "http://" are the same server, and the same account.
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
        None => ("http".to_string(), typed),
    };
    let (host, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let mut path = path.to_string();
    if let Some(pos) = path.find("/app/") {
        path.truncate(pos);
    }
    // Trailing slashes first, so ".../rest/" loses its "/rest" as well, and the first
    // request doesn't go to ".../rest/rest/ping".
    let trim = |path: &mut String| {
        while path.ends_with('/') || path.ends_with('#') {
            path.pop();
        }
    };
    trim(&mut path);
    for suffix in ["/app", "/rest"] {
        if path.ends_with(suffix) {
            path.truncate(path.len() - suffix.len());
        }
    }
    trim(&mut path);
    format!("{scheme}://{host}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_typed_addresses() {
        assert_eq!(normalize_server_url("192.168.1.10:4533"), "http://192.168.1.10:4533");
        assert_eq!(normalize_server_url(" https://music.example.com/ "), "https://music.example.com");
        assert_eq!(
            normalize_server_url("http://tower:4533/app/#/album"),
            "http://tower:4533"
        );
        assert_eq!(normalize_server_url("http://tower/music/"), "http://tower/music");
        // A trailing slash doesn't keep "/rest" or "/app" in.
        assert_eq!(normalize_server_url("https://music.example.org/rest/"), "https://music.example.org");
        assert_eq!(normalize_server_url("https://music.example.org/rest"), "https://music.example.org");
        assert_eq!(normalize_server_url("https://music.example.org/navidrome/rest//"), "https://music.example.org/navidrome");
        assert_eq!(normalize_server_url("http://tower:4533/app/"), "http://tower:4533");
        assert_eq!(normalize_server_url("http://tower:4533/app#/"), "http://tower:4533");
        // The scheme in small letters, so it's the same account however it was typed, and
        // the checks on it see it for what it is.
        assert_eq!(normalize_server_url("HTTP://tower:4533"), "http://tower:4533");
        assert_eq!(normalize_server_url("HTTPS://music.example.org/rest/"), "https://music.example.org");
        // Only the path is tidied: a server named "rest" or "app" keeps its name.
        assert_eq!(normalize_server_url("http://rest/"), "http://rest");
        assert_eq!(normalize_server_url("http://rest"), "http://rest");
        assert_eq!(normalize_server_url("http://rest/rest/"), "http://rest");
        assert_eq!(normalize_server_url("http://app/app/#/"), "http://app");
        assert_eq!(normalize_server_url("rest"), "http://rest");
        assert_eq!(normalize_server_url("app:4533/app/"), "http://app:4533");
        assert_eq!(normalize_server_url("  "), "");
    }
}
