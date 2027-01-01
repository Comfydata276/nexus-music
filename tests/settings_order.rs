// S1W: the order of the rows on Settings' Sound, Storage, Account and About pages, as the owner
// approved it on 18 Dec (briefs/settings-order-proposal.md, its "Proposed" table, Windows):
// Download quality moves from Storage to Sound, after Streaming quality; Device name moves up to
// straight under the Nexus server row; Check for updates automatically moves above Update
// channel. Nothing else moves. A source check: each page's block of `ui/pages.slint` is read,
// and its rows' titles (and its headings, as "# ...") are taken in the order they are written,
// which is the order they are laid out in.

use std::path::Path;

fn pages() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/pages.slint")).unwrap()
}

/// The text from `from` up to the first `to` after it.
fn block<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let start = text.find(from).unwrap_or_else(|| panic!("no {from:?} in ui/pages.slint"));
    let end = text[start + from.len()..].find(to).unwrap_or_else(|| panic!("no {to:?} after {from:?}")) + start + from.len();
    &text[start..end]
}

/// The rows' titles written as plain words (`title: "…"`), and the headings
/// (`SettingHeading { text: "…" }`) as "# …", in the order written. A title made of words and a
/// value (the version row's) gives its words.
fn rows(block: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut heading = false;
    for line in block.lines().map(str::trim) {
        if line.starts_with("SettingHeading {") {
            heading = true;
            continue;
        }
        let quoted = |prefix: &str| line.strip_prefix(prefix).and_then(|rest| rest.split('"').next()).map(str::to_owned);
        if heading && let Some(text) = quoted("text: \"") {
            found.push(format!("# {text}"));
            heading = false;
        } else if let Some(title) = quoted("title: \"") {
            found.push(title);
        }
    }
    found
}

#[test]
fn sound_has_both_qualities_then_play_through() {
    let text = pages();
    assert_eq!(
        rows(block(&text, "// ---- Sound ----", "// ---- Storage ----")),
        [
            "Streaming quality", "Download quality", "Play through", "Exclusive mode", "# Volume and tone",
            "Even out volume", "Level", "Level by", "Songs with nothing to go by", "Mono audio", "Equaliser", "Preamp",
        ]
    );
}

#[test]
fn storage_keeps_downloaded_songs_then_the_folder() {
    let text = pages();
    assert_eq!(
        rows(block(&text, "// ---- Storage ----", "// ---- Account ----")),
        [
            "Offline mode", "# Downloads", "Downloaded songs", "Downloads folder", "# Kept songs",
            "Keep songs as they play", "Kept songs folder", "Fetch ahead", "# Cache", "Cover art and pages",
        ]
    );
}

#[test]
fn account_has_the_device_name_under_the_nexus_server() {
    let text = pages();
    // The account rows shared with the screen of an account with no music sign-in yet: the
    // device's name is among them only where the Account page asks for it.
    let account = block(&text, "component NexusAccount", "\ncomponent SettingHeading");
    assert_eq!(rows(account), ["Nexus server", "Device name", "Your devices", "Change password"]);
    assert!(account.contains("if root.device-name: SettingRow {"), "the device name row is the Account page's alone");
    let page = block(&text, "// ---- Account ----", "// ---- About ----");
    assert!(page.contains("NexusAccount {\n                            device-name: true;\n                        }"), "the Account page shows the device name");
    assert_eq!(rows(page), ["Listening history", "Keep a history of my Jams", "Guests can steer", "Import playlists from Spotify"]);
    let elsewhere = &text[text.find("export component LoginPage").unwrap()..];
    assert!(elsewhere.contains("NexusAccount { }"), "the screen of an account with no music sign-in keeps the account rows without it");
}

#[test]
fn about_checks_for_updates_before_the_channel() {
    let text = pages();
    assert_eq!(
        rows(block(&text, "// ---- About ----", "if root.show-report: VerticalLayout")),
        [
            "Nexus Music ", "Check for updates automatically", "Update channel", "What this server records",
            "What your Nexus server records", "Send diagnostics to your Nexus server", "Diagnostics",
        ]
    );
}
