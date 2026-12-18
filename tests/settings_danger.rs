// O2 change 1: in Settings, a button that deletes, clears or removes something a person cannot
// get back with one press is red (the `danger` style of `TextButton`), as on the phone, and so
// is signing another device out; signing this PC out, or a button that only changes a
// setting, is not. A source check: each button is found by what it does when clicked, and the
// `TextButton { ... }` around that is read.

use std::path::Path;

fn source(file: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap()
}

/// The `TextButton { ... }` whose `clicked` holds `deed`, without its whitespace.
fn button_doing(file: &str, text: &str, deed: &str) -> String {
    let squeezed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let deed: String = deed.chars().filter(|c| !c.is_whitespace()).collect();
    let found: Vec<_> = squeezed.match_indices(&deed).map(|(at, _)| at).collect();
    assert_eq!(found.len(), 1, "{deed} should be pressed from exactly one place in {file}");
    let at = found[0];
    let start = squeezed[..at].rfind("TextButton{").unwrap_or_else(|| panic!("no TextButton before {deed} in {file}"));
    // The button's own block: from its opening brace to the brace that closes it.
    let mut depth = 0;
    for (offset, c) in squeezed[start..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    let block = &squeezed[start..start + offset + 1];
                    assert!(block.contains(&deed), "{deed} is not inside the TextButton found for it in {file}");
                    return block.to_owned();
                }
            }
            _ => {}
        }
    }
    panic!("the TextButton for {deed} in {file} never closes");
}

#[test]
fn destructive_settings_buttons_are_red_and_the_others_are_not() {
    let pages = source("ui/pages.slint");
    let red = [
        // Storage: Downloaded songs, and Cover art and pages.
        "Settings.remove-downloads();",
        "Settings.clear-cache();",
        // Account: Listening history ("Delete history…", which opens the password sheet).
        "Listening.show-delete();",
        // Account: Your devices, signing another device out (red as on the phone: the lead's
        // ruling). Its confirm box was already red.
        "Settings.force-out(device.id);",
    ];
    for deed in red {
        let button = button_doing("ui/pages.slint", &pages, deed);
        assert!(button.contains("danger:true;"), "the button that does {deed} should be red: {button}");
    }
    let plain = [
        // Signing this PC out: not red, as on the phone.
        "App.sign-out();",
        // Settings only: the folders back to their default, the equaliser back to flat.
        "Settings.reset-downloads-folder();",
        "Settings.reset-songs-folder();",
        "Settings.reset-eq();",
    ];
    for deed in plain {
        let button = button_doing("ui/pages.slint", &pages, deed);
        assert!(!button.contains("danger:"), "the button that does {deed} should not be red: {button}");
    }
}

#[test]
fn the_delete_history_sheet_keeps_its_red_button() {
    // The sheet that "Delete history…" opens already has a red "Delete history"; it stays so.
    let listening = source("ui/listening.slint");
    let button = button_doing("ui/listening.slint", &listening, "clicked=>{sheet.submit();}");
    assert!(button.contains("danger:true;"), "{button}");
}
