// O2 change 4: a segmented choice (Download quality, Streaming quality, Interface size and the
// rest in Settings) keeps its size whichever option is chosen. The chosen option's caption is
// drawn heavier; before this change each option was as wide as its caption at the weight it
// had, so choosing "High" (26 px at weight 500, 27 px at 600, in Hanken Grotesk at 13 px) made
// the control a pixel wider and moved what is beside and below it.

use std::rc::Rc;

use slint::{
    ComponentHandle, Model,
    platform::{
        Platform, PlatformError, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    },
};

// The option lists Settings gives its segmented choices (src/config.rs), and the update
// channel's, written out here: a list handed in later from Rust is not laid out until drawn.
slint::slint! {
    #[edition = "1.19"]
    import "../ui/fonts/HankenGrotesk-Regular.ttf";
    import "../ui/fonts/HankenGrotesk-Medium.ttf";
    import "../ui/fonts/HankenGrotesk-SemiBold.ttf";
    import "../ui/fonts/HankenGrotesk-Bold.ttf";
    import { Segmented } from "../ui/widgets.slint";

    export component ChoiceTest inherits Window {
        default-font-family: "Hanken Grotesk";
        width: 700px;
        height: 500px;
        in property <int> selected;
        out property <[length]> widths: [
            quality.width, scale.width, channel.width, ahead.width, space.width, level.width,
            mode.width, untagged.width, preamp.width,
        ];
        out property <[int]> counts: [4, 4, 2, 5, 6, 3, 3, 4, 6];

        quality := Segmented { y: 0px; options: ["Low", "Normal", "High", "Lossless"]; selected: root.selected; }
        scale := Segmented { y: 40px; options: ["Small", "Normal", "Large", "Larger"]; selected: root.selected; }
        channel := Segmented { y: 80px; options: ["Stable", "Beta"]; selected: root.selected; }
        ahead := Segmented { y: 120px; options: ["Off", "1", "3", "5", "10"]; selected: root.selected; }
        space := Segmented { y: 160px; options: ["Off", "1 GB", "2 GB", "5 GB", "10 GB", "20 GB"]; selected: root.selected; }
        level := Segmented { y: 200px; options: ["Quiet", "Normal", "Loud"]; selected: root.selected; }
        mode := Segmented { y: 240px; options: ["Auto", "Song", "Album"]; selected: root.selected; }
        untagged := Segmented { y: 280px; options: ["Leave", "3 dB", "6 dB", "9 dB"]; selected: root.selected; }
        preamp := Segmented { y: 320px; options: ["Auto", "Off", "3 dB", "6 dB", "9 dB", "12 dB"]; selected: root.selected; }
    }
}

struct TestPlatform;

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn widths(test: &ChoiceTest) -> Vec<f32> {
    test.get_widths().iter().collect()
}

#[test]
fn a_segmented_choice_is_the_same_width_whichever_option_is_chosen() {
    slint::platform::set_platform(Box::new(TestPlatform)).unwrap();
    // Chosen one after another in one window (as a person clicks), and with the choice already
    // made when the window opens (as Settings opens on a saved choice).
    let live = ChoiceTest::new().unwrap();
    live.show().unwrap();
    let counts: Vec<i32> = live.get_counts().iter().collect();
    let mut seen: Vec<Vec<f32>> = vec![Vec::new(); counts.len()];
    for selected in 0..6 {
        live.set_selected(selected);
        let fresh = ChoiceTest::new().unwrap();
        fresh.set_selected(selected);
        for (control, (now, opened)) in widths(&live).into_iter().zip(widths(&fresh)).enumerate() {
            if selected < counts[control] {
                seen[control].push(now);
                seen[control].push(opened);
            }
        }
    }
    for (control, widths) in seen.iter().enumerate() {
        assert!(widths[0] > 40.0, "control {control}: its options were not laid out ({widths:?})");
        assert!(
            widths.iter().all(|width| *width == widths[0]),
            "control {control}: its width with each option chosen in turn (live, then opened so): {widths:?}",
        );
    }
}
