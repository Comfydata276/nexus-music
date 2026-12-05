use std::{cell::RefCell, rc::Rc};

use slint::{
    ComponentHandle, LogicalPosition,
    platform::{
        Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    },
};

slint::slint! {
    #[edition = "1.19"]
    import { Slider } from "../ui/widgets.slint";

    export component RailTest inherits Window {
        width: 200px;
        height: 32px;
        in property <bool> ready;
        in property <int> target-revision;
        callback seek(float);

        Slider {
            width: 200px;
            y: 8px;
            enabled: root.ready;
            gesture-revision: root.target-revision;
            released(value) => { root.seek(value); }
        }
    }
}

struct TestPlatform;

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn slider_releases_only_the_armed_gesture_on_the_same_target() {
    slint::platform::set_platform(Box::new(TestPlatform)).unwrap();
    let rail = RailTest::new().unwrap();
    rail.show().unwrap();
    let seeks = Rc::new(RefCell::new(Vec::new()));
    let observed = seeks.clone();
    rail.on_seek(move |fraction| observed.borrow_mut().push(fraction));

    let press = |x| rail.window().dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(x, 16.0),
        button: PointerEventButton::Left,
    });
    let release = |x| rail.window().dispatch_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(x, 16.0),
        button: PointerEventButton::Left,
    });

    let flush = slint::platform::update_timers_and_animations;
    let moved = |x| rail.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(x, 16.0),
    });

    press(100.0);
    rail.set_ready(true);
    flush();
    release(100.0);
    assert!(seeks.borrow().is_empty(), "unmatched up sent {:?}", seeks.borrow());

    press(100.0);
    release(100.0);
    assert_eq!(*seeks.borrow(), [0.5]);

    press(50.0);
    moved(150.0);
    release(150.0);
    assert_eq!(*seeks.borrow(), [0.5, 0.75]);

    // The mouse-up alone cannot reuse the last drag's fraction.
    release(75.0);
    assert_eq!(*seeks.borrow(), [0.5, 0.75]);

    // The new track can be seekable throughout the transition.
    press(100.0);
    rail.set_target_revision(1);
    flush();
    moved(160.0);
    release(160.0);
    assert_eq!(*seeks.borrow(), [0.5, 0.75]);

    press(100.0);
    rail.set_ready(false);
    flush();
    rail.set_ready(true);
    flush();
    release(100.0);
    assert_eq!(*seeks.borrow(), [0.5, 0.75]);

    // A fresh up after the pointer exits cannot finish the cancelled drag.
    press(100.0);
    rail.window().dispatch_event(WindowEvent::PointerExited);
    release(100.0);
    assert_eq!(*seeks.borrow(), [0.5, 0.75]);

    press(0.0);
    release(0.0);
    assert_eq!(*seeks.borrow(), [0.5, 0.75, 0.0]);
}
