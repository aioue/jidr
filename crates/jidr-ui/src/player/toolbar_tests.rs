//! The device toolbar's tooltips (#205): every button says what it does,
//! after the Tooltip spec's 500 ms hover delay.

use std::time::Duration;

use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, Model};

use crate::goldens::{Variant, device_tab};
use crate::i18n::{self, Lang};
use crate::{AppWindow, PlayerTools, offscreen};

const W: u32 = 1440;
const H: u32 = 900;

/// The pixels of `w`×`h` at (`x`, `y`) in a fresh render.
fn region(app: &AppWindow, x: usize, y: usize, w: usize, h: usize) -> Vec<u8> {
    let buf = offscreen::render(app.window(), W, H).unwrap();
    let stride = buf.width() as usize * 4;
    buf.as_bytes()
        .chunks(stride)
        .skip(y)
        .take(h)
        .flat_map(|row| row[x * 4..(x + w) * 4].iter().copied())
        .collect()
}

fn labels(app: &AppWindow) -> Vec<(String, String, String)> {
    app.global::<PlayerTools>()
        .get_all()
        .iter()
        .map(|t| (t.id.to_string(), t.label.to_string(), t.kbd.to_string()))
        .collect()
}

#[test]
fn every_toolbar_button_has_a_label_in_every_language() {
    offscreen::init().unwrap();
    let app = device_tab(Variant::Dark, 0).unwrap();
    let english = labels(&app);
    assert_eq!(english.len(), 13);
    for (id, label, _) in &english {
        assert!(!label.trim().is_empty(), "{id} has no label");
    }
    // The shortcuts are the ones app.slint handles (`meta-key`,
    // `fullscreen-key`); the others have none.
    let kbd = |id: &str| {
        english
            .iter()
            .find(|(i, ..)| i == id)
            .map(|(.., k)| k.clone())
            .unwrap()
    };
    assert_eq!(kbd("screenshot"), "⇧⌘S");
    assert_eq!(kbd("pixel-perfect"), "⌥⌘0");
    assert_eq!(kbd("fullscreen"), "⌃⌘F");
    assert_eq!(kbd("home"), "");

    for lang in Lang::ALL {
        i18n::set(lang);
        for (id, label, _) in labels(&app) {
            assert!(!label.trim().is_empty(), "{id} has no {lang:?} label");
            if lang == Lang::Ar {
                let en = english.iter().find(|(i, ..)| *i == id).unwrap();
                assert_ne!(label, en.1, "{id} is not translated");
            }
        }
    }
    i18n::set(Lang::En);

    // Linux and Windows spell the chords out.
    app.global::<crate::Platform>().set_mac(false);
    let off_mac = labels(&app);
    let kbd = |id: &str| off_mac.iter().find(|(i, ..)| i == id).unwrap().2.clone();
    assert_eq!(kbd("screenshot"), "Ctrl+Shift+S");
    assert_eq!(kbd("pixel-perfect"), "Ctrl+Alt+0");
}

#[test]
fn hovering_a_toolbar_button_shows_its_tooltip_after_the_delay() {
    offscreen::init().unwrap();
    let app = device_tab(Variant::Dark, 0).unwrap();
    app.show().unwrap();
    // The toolbar's first button (Back) is centred at (1096, 69) at this
    // size; the tooltip opens 8 px below the pointer, toward the end edge,
    // over the widget panel. Look past the button's own hover background.
    let (px, py) = (1096.0, 69.0);
    let (x, y, w, h) = (1120, 81, 30, 16);
    let idle = region(&app, x, y, w, h);

    app.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(px, py),
    });
    assert_eq!(region(&app, x, y, w, h), idle, "no tooltip before 500 ms");

    std::thread::sleep(Duration::from_millis(600));
    assert_ne!(
        region(&app, x, y, w, h),
        idle,
        "the tooltip shows after 500 ms"
    );

    app.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(600.0, 450.0),
    });
    assert_eq!(region(&app, x, y, w, h), idle, "leaving hides it");
}
