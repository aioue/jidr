//! The Library's live preview (#203): clicking the phone picture on a
//! running device's page shows its screen there, small, read-only and a few
//! frames a second, until it is clicked again. View state only (off at
//! start, never saved).
//!
//! It is on for at most one device, and only runs while its picture can be
//! seen:
//!
//! - it turns off when the device stops or hibernates (watching it doesn't
//!   keep it from auto-hibernating), another device, phone or simulator
//!   is selected, or its stream ends or fails (the plain picture comes back,
//!   with no error);
//! - it pauses while a device tab or the snapshots page is open, or the
//!   window is hidden or minimised, and goes on when the picture is back.
//!
//! Off or paused, no stream is open and nothing runs. Frames come from the
//! daemon's screen stream ([`crate::screen`]); the daemon scales them.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use jidr_client::stream::ScreenOpen;
use jidr_core::DeviceStatus;
use jidr_core::stream::TARGET_EMULATOR;
use slint::winit_030::{WinitWindowAccessor, winit::event::WindowEvent};
use slint::{ComponentHandle, Image};
use uuid::Uuid;

use crate::app::Ctx;
use crate::screen::{Event, ScreenSession};

/// The most frames a second the preview asks for; a still screen sends none.
const FPS: u32 = 5;
/// The longer side of the picture's screen, in logical pixels (`Silhouette`
/// in `launcher.slint`: 120 less its 5 px bezel on each side).
const LONG_SIDE: f32 = 110.0;

/// An open stream: dropping it closes it.
type Stream = Box<dyn Any>;
/// Opens a device's screen, `None` when it can't.
type Source = Rc<dyn Fn(&Rc<Ctx>, Uuid) -> Option<Stream>>;

struct Preview {
    /// The device the person turned the preview on for.
    on: Option<Uuid>,
    /// The window can't be seen: covered, or minimised where only that is known.
    covered: bool,
    minimised: bool,
    live: Option<(Uuid, Stream)>,
    source: Source,
}

thread_local! {
    static PREVIEW: RefCell<Preview> = RefCell::new(Preview {
        on: None,
        covered: false,
        minimised: false,
        live: None,
        source: Rc::new(open),
    });
}

pub fn wire(ctx: &Rc<Ctx>) {
    let c = ctx.clone();
    ctx.app.on_toggle_preview(move || toggle(&c));
    let c = ctx.clone();
    ctx.app.on_sync_preview(move || sync(&c));
}

/// Turns the preview of the device whose page shows on or off.
fn toggle(ctx: &Rc<Ctx>) {
    let device = selected(ctx);
    PREVIEW.with_borrow_mut(|p| p.on = if p.on == device { None } else { device });
    sync(ctx);
}

/// The device selected in the Library when it can have a preview: a running
/// emulator of this machine ([`crate::app::screen_here`]).
fn selected(ctx: &Rc<Ctx>) -> Option<Uuid> {
    let st = ctx.state.borrow();
    // What the window shows: -1 with a phone or a simulator selected.
    let (host, id) = st.device_at(ctx.app.get_selected())?;
    let running = matches!(st.device(&host, id)?.device.status, DeviceStatus::Running);
    (running && crate::app::screen_here(&host)).then_some(id)
}

/// Opens or closes the stream to match the view (UI thread). Called after
/// every selection, tab, data or window change.
pub fn sync(ctx: &Rc<Ctx>) {
    let app = &ctx.app;
    let device = selected(ctx);
    let page = app.get_active_tab() < 0 && !app.get_snapshots_open();
    let (on, want, change) = PREVIEW.with_borrow_mut(|p| {
        if p.on != device {
            p.on = None;
        }
        let want = p.on.filter(|_| page && !p.covered && !p.minimised);
        (p.on, want, p.live.as_ref().map(|l| l.0) != want)
    });
    app.set_preview_can(device.is_some());
    app.set_preview_on(on.is_some());
    if !change {
        return;
    }
    close(ctx);
    let Some(id) = want else { return };
    let source = PREVIEW.with_borrow(|p| p.source.clone());
    match source(ctx, id) {
        Some(stream) => PREVIEW.with_borrow_mut(|p| p.live = Some((id, stream))),
        None => off(ctx),
    }
}

/// Closes the stream and brings the plain picture back.
fn close(ctx: &Rc<Ctx>) {
    drop(PREVIEW.with_borrow_mut(|p| p.live.take()));
    ctx.app.set_preview_has_frame(false);
    ctx.app.set_preview_frame(Image::default());
}

fn off(ctx: &Rc<Ctx>) {
    PREVIEW.with_borrow_mut(|p| p.on = None);
    ctx.app.set_preview_on(false);
    close(ctx);
}

/// The real [`Source`]: the daemon's screen stream.
fn open(ctx: &Rc<Ctx>, id: Uuid) -> Option<Stream> {
    let bridge = ctx.bridge_of(id)?;
    let client = bridge.client()?;
    // A square box: a frame fits it upright and on its side, so turning the
    // device needs no resize.
    let side = (LONG_SIDE * ctx.app.window().scale_factor()).ceil() as u32;
    let screen = ScreenOpen {
        target: TARGET_EMULATOR.into(),
        device: id.to_string(),
        max_width: Some(side),
        max_height: Some(side),
        fps: Some(FPS),
        // Looking at the Library isn't using the device: it may hibernate.
        watch_only: true,
    };
    let session = ScreenSession::open(&bridge.handle(), client, screen, |e| {
        if let Some(c) = crate::app::ctx() {
            on_event(&c, e);
        }
    });
    Some(Box::new(session))
}

fn on_event(ctx: &Rc<Ctx>, event: Event) {
    match event {
        Event::Frame(f) => {
            let app = &ctx.app;
            app.set_preview_landscape(f.pixels.width() > f.pixels.height());
            app.set_preview_frame(Image::from_rgba8(f.pixels));
            app.set_preview_has_frame(true);
        }
        Event::Ended(how) => {
            if let Err(e) = how {
                tracing::info!("the live preview stopped: {e}");
            }
            off(ctx);
        }
    }
}

/// Whether the main window can't be seen, so a screen loop has nobody to
/// draw for.
pub(crate) fn hidden() -> bool {
    PREVIEW.with_borrow(|p| p.covered || p.minimised)
}

/// Follows whether the main window can be seen. macOS and X11 say when it is
/// covered, hidden or minimised; Windows says minimised only. Wayland says
/// neither.
pub fn window_event(ctx: &Rc<Ctx>, event: &WindowEvent) {
    let covered = match event {
        WindowEvent::Occluded(covered) => Some(*covered),
        // Settings may stay open after the main window.
        WindowEvent::CloseRequested => Some(true),
        WindowEvent::Resized(_) | WindowEvent::Focused(_) => None,
        _ => return,
    };
    let minimised = ctx
        .app
        .window()
        .with_winit_window(|w| w.is_minimized())
        .flatten()
        .unwrap_or(false);
    seen(ctx, covered, minimised);
}

fn seen(ctx: &Rc<Ctx>, covered: Option<bool>, minimised: bool) {
    let changed = PREVIEW.with_borrow_mut(|p| {
        let before = (p.covered, p.minimised);
        p.covered = covered.unwrap_or(p.covered);
        p.minimised = minimised;
        before != (p.covered, p.minimised)
    });
    if changed {
        sync(ctx);
        // The phone's and the simulator's screen loops stop and go on too.
        crate::phones::sync(ctx);
        crate::simulators::sync(ctx);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use jidr_core::JidrError;
    use jidr_core::stream::ScreenFrameHeader;
    use slint::platform::{Key, PointerEventButton, WindowEvent as Input};
    use slint::{LogicalPosition, SharedPixelBuffer};

    use super::*;
    use crate::AppWindow;
    use crate::app::tests::test_ctx;
    use crate::bridge::{Data, HostKey};
    use crate::screen::Frame;

    /// What the fake source opened, and how many of those are still open.
    #[derive(Default)]
    struct Fake {
        opened: RefCell<Vec<Uuid>>,
        open: Cell<usize>,
        refuse: Cell<bool>,
    }

    struct FakeStream(Rc<Fake>);

    impl Drop for FakeStream {
        fn drop(&mut self) {
            self.0.open.set(self.0.open.get() - 1);
        }
    }

    struct Setup {
        ctx: Rc<Ctx>,
        fake: Rc<Fake>,
        devices: Vec<Uuid>,
        _tmp: tempfile::TempDir,
    }

    impl Setup {
        /// Two running devices, the first one's page open, a fake source.
        fn new() -> Self {
            crate::offscreen::init().unwrap();
            crate::i18n::set(crate::i18n::Lang::En);
            let tmp = tempfile::tempdir().unwrap();
            let app = AppWindow::new().unwrap();
            let ctx = test_ctx(&app, tmp.path());
            let fake = Rc::new(Fake::default());
            let f = fake.clone();
            PREVIEW.with_borrow_mut(|p| {
                p.source = Rc::new(move |_, id| {
                    if f.refuse.get() {
                        return None;
                    }
                    f.opened.borrow_mut().push(id);
                    f.open.set(f.open.get() + 1);
                    Some(Box::new(FakeStream(f.clone())))
                });
            });
            let first = crate::fixtures::device_infos()[0].clone();
            assert!(matches!(first.device.status, DeviceStatus::Running));
            let mut second = first.clone();
            second.device.id = Uuid::from_u128(77);
            second.device.name = "Second".into();
            let devices = vec![first.device.id, second.device.id];
            ctx.state.borrow_mut().data.insert(
                HostKey::Local,
                Data {
                    devices: vec![first, second],
                    phones: crate::fixtures::phones(),
                    sdk_ready: true,
                    ..Data::default()
                },
            );
            crate::launcher::wire(&ctx);
            wire(&ctx);
            ctx.rerender();
            Self {
                ctx,
                fake,
                devices,
                _tmp: tmp,
            }
        }

        fn app(&self) -> &AppWindow {
            &self.ctx.app
        }

        fn click(&self) {
            self.app().invoke_toggle_preview();
        }

        /// (Shown as on, streams open).
        fn state(&self) -> (bool, usize) {
            (self.app().get_preview_on(), self.fake.open.get())
        }

        fn frame(&self, width: u32, height: u32) {
            let header = ScreenFrameHeader {
                version: 1,
                flags: 1,
                quarter: 0,
                width: width as u16,
                height: height as u16,
                seq: 1,
                captured_ms: 0,
            };
            let pixels = SharedPixelBuffer::new(width, height);
            on_event(&self.ctx, Event::Frame(Frame { header, pixels }));
        }
    }

    #[test]
    fn it_is_off_at_first_and_a_click_turns_it_on_and_off() {
        let t = Setup::new();
        assert!(t.app().get_preview_can());
        assert_eq!(t.state(), (false, 0), "off by default");
        t.click();
        assert_eq!(t.state(), (true, 1));
        assert_eq!(*t.fake.opened.borrow(), [t.devices[0]]);
        assert!(!t.app().get_preview_has_frame(), "plain until a frame");
        t.frame(100, 220);
        assert!(t.app().get_preview_has_frame());
        assert!(!t.app().get_preview_landscape());
        t.frame(220, 100);
        assert!(t.app().get_preview_landscape(), "the device was turned");
        // More of the same data doesn't open it again.
        t.ctx.rerender();
        assert_eq!(t.fake.opened.borrow().len(), 1);
        t.click();
        assert_eq!(t.state(), (false, 0));
        assert!(!t.app().get_preview_has_frame());
    }

    #[test]
    fn it_turns_off_when_the_device_stops() {
        let t = Setup::new();
        t.click();
        t.frame(100, 220);
        let set = |status| {
            let data = {
                let mut st = t.ctx.state.borrow_mut();
                let data = st.data.get_mut(&HostKey::Local).unwrap();
                data.devices[0].device.status = status;
                data.clone()
            };
            crate::app::apply_data(t.app(), HostKey::Local, data);
        };
        set(DeviceStatus::Stopped);
        assert_eq!(t.state(), (false, 0));
        assert!(!t.app().get_preview_can() && !t.app().get_preview_has_frame());
        t.click();
        assert_eq!(t.state(), (false, 0), "a stopped device has no preview");
        set(DeviceStatus::Running);
        assert_eq!(t.state(), (false, 0), "a restart doesn't turn it on");
        t.click();
        t.frame(100, 220);
        set(DeviceStatus::Hibernated);
        assert_eq!(t.state(), (false, 0), "nor does it outlive hibernation");
        assert!(!t.app().get_preview_has_frame());
    }

    #[test]
    fn it_turns_off_when_something_else_is_selected() {
        let t = Setup::new();
        t.click();
        t.app().invoke_select_device(1);
        assert_eq!(t.state(), (false, 0));
        t.click();
        assert_eq!(*t.fake.opened.borrow(), t.devices);
        t.app().invoke_select_device(0);
        assert_eq!(t.state(), (false, 0));

        t.click();
        let phone = t.ctx.state.borrow().phone_at(0);
        t.ctx.state.borrow_mut().selected_phone = phone;
        t.ctx.rerender();
        assert_eq!(t.state(), (false, 0));
        assert!(!t.app().get_preview_can());
    }

    #[test]
    fn it_pauses_while_the_picture_is_out_of_sight() {
        let t = Setup::new();
        t.click();
        let seen_again = |n: usize| {
            assert_eq!(t.state(), (true, 1));
            assert_eq!(t.fake.opened.borrow().len(), n);
        };

        // The device's own player.
        t.app().invoke_open_device(0);
        assert_eq!(t.fake.open.get(), 0);
        t.app().invoke_shortcut("library".into());
        seen_again(2);

        // The snapshots page.
        t.app().set_snapshots_open(true);
        t.app().invoke_sync_preview();
        assert_eq!(t.fake.open.get(), 0);
        t.app().set_snapshots_open(false);
        t.app().invoke_sync_preview();
        seen_again(3);

        // The window covered or hidden; losing the focus meanwhile says nothing.
        seen(&t.ctx, Some(true), false);
        assert_eq!(t.fake.open.get(), 0);
        seen(&t.ctx, None, false);
        assert_eq!(t.fake.open.get(), 0);
        seen(&t.ctx, Some(false), false);
        seen_again(4);

        // Minimised.
        seen(&t.ctx, None, true);
        assert_eq!(t.fake.open.get(), 0);
        seen(&t.ctx, None, false);
        seen_again(5);
    }

    #[test]
    fn phone_and_simulator_screens_stop_while_the_window_is_out_of_sight() {
        let t = Setup::new();
        let serial = crate::fixtures::phones()[0].serial.clone();
        let sim = crate::fixtures::sims()
            .into_iter()
            .find(|s| s.state == jidr_core::SimState::Booted)
            .unwrap();
        {
            let mut st = t.ctx.state.borrow_mut();
            st.data.get_mut(&HostKey::Local).unwrap().sims = vec![sim.clone()];
            st.selected_phone = Some((HostKey::Local, serial.clone()));
            st.phone_open = true;
            st.selected_sim = Some((HostKey::Local, sim.udid.clone()));
            st.sim_open = true;
        }
        let both = || (crate::phones::following(), crate::simulators::following());
        let on = (Some(serial), Some(sim.udid));
        crate::phones::sync(&t.ctx);
        crate::simulators::sync(&t.ctx);
        assert_eq!(both(), on);
        seen(&t.ctx, Some(true), false);
        assert_eq!(both(), (None, None), "covered");
        // Fresh data while covered doesn't start them again.
        crate::phones::sync(&t.ctx);
        crate::simulators::sync(&t.ctx);
        assert_eq!(both(), (None, None));
        seen(&t.ctx, Some(false), false);
        assert_eq!(both(), on);
        seen(&t.ctx, None, true);
        assert_eq!(both(), (None, None), "minimised");
        seen(&t.ctx, None, false);
        assert_eq!(both(), on);
    }

    #[test]
    fn a_failed_stream_goes_back_to_the_plain_picture_quietly() {
        let t = Setup::new();
        t.click();
        t.frame(100, 220);
        on_event(&t.ctx, Event::Ended(Err(JidrError::unexpected("gone"))));
        assert_eq!(t.state(), (false, 0));
        assert!(!t.app().get_preview_has_frame());
        assert_eq!(t.app().get_toast(), "");
        // One that can't be opened at all.
        t.fake.refuse.set(true);
        t.click();
        assert_eq!(t.state(), (false, 0));
        assert_eq!(t.app().get_toast(), "");
        // And it can be turned on again.
        t.fake.refuse.set(false);
        t.click();
        assert_eq!(t.state(), (true, 1));
    }

    #[test]
    fn a_device_on_a_saved_host_has_no_preview() {
        let t = Setup::new();
        {
            let mut st = t.ctx.state.borrow_mut();
            let data = st.data.remove(&HostKey::Local).unwrap();
            st.data.insert(HostKey::Remote("mini".into()), data);
        }
        t.ctx.rerender();
        assert!(!t.app().get_preview_can());
        t.click();
        assert_eq!(t.state(), (false, 0));
    }

    /// The picture itself: a click, and Tab then Space. Other keys keep
    /// their Library meaning while it has the focus.
    #[test]
    fn the_picture_takes_clicks_and_the_keyboard() {
        let t = Setup::new();
        let w = t.app().window();
        crate::offscreen::render(w, 1440, 900).unwrap();
        // The picture's middle: the page starts after the sidebar and under
        // the title bar, and the picture (72×120) is at its 32, 28.
        let theme = t.app().global::<crate::Theme>();
        let position = LogicalPosition::new(
            theme.get_window_sidebar_width() + 32.0 + 36.0,
            theme.get_window_titlebar_height() + 28.0 + 60.0,
        );
        let button = PointerEventButton::Left;
        w.dispatch_event(Input::PointerPressed { position, button });
        w.dispatch_event(Input::PointerReleased { position, button });
        assert_eq!(t.state(), (true, 1));

        let press = |text: slint::SharedString| {
            w.dispatch_event(Input::KeyPressed { text: text.clone() });
            w.dispatch_event(Input::KeyReleased { text });
        };
        // The title bar's and sidebar's buttons come first in the Tab order.
        for _ in 0..40 {
            press(Key::Tab.into());
            press(" ".into());
            if t.state() == (false, 0) {
                break;
            }
        }
        assert_eq!(t.state(), (false, 0));
        press(" ".into());
        assert_eq!(t.state(), (true, 1));
        press(Key::Return.into());
        assert!(t.app().get_active_tab() >= 0, "↵ still opens the player");
        assert_eq!(t.fake.open.get(), 0);
    }
}
