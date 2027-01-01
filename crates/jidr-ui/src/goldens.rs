//! The golden snapshot cases: every screen and state, filled with the
//! PRODUCT.md §7 fixtures. Rendered by `examples/snapshot.rs`.

use jidr_core::RootMode;
use slint::{ComponentHandle, Model, Rgba8Pixel, SharedPixelBuffer};

use crate::i18n::{self, Lang};
use crate::launcher::models;
use crate::{
    AppWindow, ConnState, DetectRow, JobTone, JobVm, PlanRow, RootChoice, SettingsWindow,
    SetupWindow, Theme, device_form, fixtures, model, offscreen, palette, settings,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    Dark,
    Light,
    /// Dark, mirrored for right-to-left (D33).
    Rtl,
}

impl Variant {
    pub const ALL: [Variant; 3] = [Variant::Dark, Variant::Light, Variant::Rtl];

    pub fn suffix(self) -> &'static str {
        match self {
            Variant::Dark => "dark",
            Variant::Light => "light",
            Variant::Rtl => "rtl",
        }
    }
}

pub type Render = fn(Variant) -> Result<SharedPixelBuffer<Rgba8Pixel>, String>;

pub struct Case {
    pub name: &'static str,
    pub render: Render,
}

/// Applies a variant and the current language (`i18n::set` before the
/// render) to a freshly created component. Snapshots freeze motion
/// (spinners, transitions) by turning Reduce Motion on.
pub fn apply<C: ComponentHandle>(c: &C, v: Variant)
where
    for<'a> Theme<'a>: slint::Global<'a, C>,
    for<'a> crate::Platform<'a>: slint::Global<'a, C>,
{
    // Slint loads its bundled translations with the first component and
    // picks the machine's locale; select the snapshot's language instead.
    let lang = i18n::current();
    i18n::set(lang);
    i18n::theme(c);
    // Snapshots show the macOS window on every host.
    c.global::<crate::Platform>().set_mac(true);
    let theme = c.global::<Theme>();
    theme.set_dark(v != Variant::Light);
    theme.set_rtl(v == Variant::Rtl || lang.rtl());
    theme.set_reduce_motion(true);
}

/// The screens with goldens in every translation (issue #29), dark and
/// light: the launcher, the create sheet, the player with its widget panel,
/// root progress and success, and Settings.
pub const LOCALE_SCREENS: [&str; 6] = [
    "launcher-populated",
    "create-google-apis",
    "player-running",
    "root-progress",
    "root-success",
    "settings-general",
];
/// More right-to-left checks in Arabic: English logcat lines inside the
/// mirrored player, the sensors panel's sliders, and the longest texts of the
/// RAM card and the root mode cards.
pub const ARABIC_SCREENS: [&str; 4] = [
    "player-logcat",
    "widgets-sensors",
    "budget-full",
    "create-play-store",
];
pub const LOCALE_VARIANTS: [Variant; 2] = [Variant::Dark, Variant::Light];

/// `(language, case)` for every locale golden, named `<case>.<lang>.<variant>`.
pub fn locale_cases() -> Vec<(Lang, Case)> {
    let all = cases();
    Lang::ALL
        .into_iter()
        .filter(|l| *l != Lang::En)
        .flat_map(|lang| {
            all.iter()
                .filter(move |c| {
                    LOCALE_SCREENS.contains(&c.name)
                        || (lang == Lang::Ar && ARABIC_SCREENS.contains(&c.name))
                })
                .map(move |c| {
                    (
                        lang,
                        Case {
                            name: c.name,
                            render: c.render,
                        },
                    )
                })
        })
        .collect()
}

fn app(v: Variant) -> Result<AppWindow, String> {
    let app = AppWindow::new().map_err(|e| e.to_string())?;
    apply(&app, v);
    Ok(app)
}

pub(crate) fn shot<C: ComponentHandle>(
    c: &C,
    w: u32,
    h: u32,
) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    offscreen::render(c.window(), w, h).map_err(|e| e.to_string())
}

fn create_sheet(
    v: Variant,
    play_store: bool,
    edit: bool,
) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let app = populated(v)?;
    let profiles = fixtures::profiles();
    let images = fixtures::system_images();
    let jobs = vec![fixtures::download_job()];
    app.set_profiles(models(device_form::profile_options(&profiles)));
    app.set_images(models(device_form::image_rows(&images, &jobs)));
    let mut form = device_form::new_form(&profiles, &images, &[], RootChoice::Shell);
    if edit {
        let hib = device_form::HibernateChoices::device(30, None);
        form = device_form::edit_form(&fixtures::device_infos()[1], &profiles, &hib);
        app.set_hibernate_options(models(hib.options));
    } else if play_store {
        form.name = "Play Store test 2".into();
        form.image = images
            .iter()
            .position(|i| i.image.api == 33)
            .map(|i| i as i32)
            .unwrap_or(0);
        form.root = RootChoice::None;
    } else {
        form.name = "Checkout test".into();
    }
    app.set_form(form);
    app.set_sheet_open(true);
    shot(&app, 1440, 900)
}

fn setup(v: Variant, step: i32) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let w = SetupWindow::new().map_err(|e| e.to_string())?;
    apply(&w, v);
    w.set_step(step);
    w.set_detect(models(vec![
        DetectRow {
            path: "~/Library/Android/sdk".into(),
            state: "Not found".into(),
            found: false,
        },
        DetectRow {
            path: "$ANDROID_HOME".into(),
            state: "Not set".into(),
            found: false,
        },
        DetectRow {
            path: "$ANDROID_SDK_ROOT".into(),
            state: "Not set".into(),
            found: false,
        },
    ]));
    w.set_plan(models(vec![
        PlanRow {
            label: "Android Emulator".into(),
            size: "0.3 GB".into(),
        },
        PlanRow {
            label: "Android 15 (API 35) · Google APIs · arm64".into(),
            size: "2.0 GB".into(),
        },
    ]));
    w.set_plan_dir("~/Library/Application Support/Jidr/sdk".into());
    w.set_plan_total("2.3 GB".into());
    w.set_license_title("Android Software Development Kit License Agreement".into());
    w.set_license_text(fixtures::LICENSE_EXCERPT.into());
    w.set_accepted_note(
        "License accepted Oct 13, 14:01. You can close this window; downloads keep going in Jobs."
            .into(),
    );
    let row = |title: &str, tone, p: f32, detail: &str, eta: &str| JobVm {
        id: "".into(),
        title: title.into(),
        tone,
        progress: p,
        indeterminate: false,
        detail: detail.into(),
        eta: eta.into(),
        cancellable: false,
    };
    w.set_downloads(models(vec![
        row(
            "Android Emulator",
            JobTone::Done,
            1.0,
            "0.3 / 0.3 GB",
            "Done",
        ),
        row(
            "Android 15 (API 35) image",
            JobTone::Running,
            0.6,
            "1.2 / 2.0 GB · 18 MB/s",
            "About 1 min left",
        ),
        row(
            "Verify checksums",
            JobTone::Queued,
            0.0,
            "Queued",
            "After download",
        ),
    ]));
    let profiles = fixtures::profiles();
    let images: Vec<_> = fixtures::system_images()
        .into_iter()
        .filter(|i| i.image.api == 35 && i.installed_in.is_some())
        .collect();
    let mut form = device_form::new_form(&profiles, &images, &[], RootChoice::Shell);
    form.name = "Pixel-ish 6.1".into();
    w.set_form(form);
    w.set_profiles(models(device_form::profile_options(&profiles)));
    w.set_image_label("Android 15 · API 35 · Google APIs".into());
    w.set_image_status("Installed · 2.0 GB".into());
    shot(&w, 760, 580)
}

fn settings_tab(v: Variant, tab: i32) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    shot(&settings_window(v, tab)?, 820, 700)
}

fn settings_window(v: Variant, tab: i32) -> Result<SettingsWindow, String> {
    let w = SettingsWindow::new().map_err(|e| e.to_string())?;
    apply(&w, v);
    w.set_tab(tab);
    w.set_version("0.1.0".into());
    w.set_tile_options(models(settings::tile_options()));
    w.set_sdk_path("~/Library/Application Support/Jidr/sdk".into());
    w.set_sdk_note("License accepted Oct 13, 14:01".into());
    let infos = fixtures::device_infos();
    w.set_device_usage(models(settings::device_usage(
        &infos,
        &[(uuid::Uuid::from_u128(1), 3)],
    )));
    w.set_image_usage(models(settings::image_usage(
        &fixtures::system_images(),
        &infos,
    )));
    w.set_cache_size("0.4 GB".into());
    settings::set_hibernate(&w, 30);
    Ok(w)
}

/// The launcher with the budget meter for a Mac with `total_gb` of RAM.
fn with_budget(v: Variant, total_gb: u64) -> Result<AppWindow, String> {
    let app = populated(v)?;
    set_budget(&app, &fixtures::device_infos(), total_gb);
    Ok(app)
}

fn set_budget(app: &AppWindow, infos: &[model::DeviceInfo], total_gb: u64) {
    app.set_budget(model::budget_vm(
        &fixtures::budget(total_gb),
        model::typical_mb(infos),
    ));
}

/// The launcher showing `infos`, `selected` picked, budget near (32 GB).
fn launcher_with(
    v: Variant,
    infos: &[model::DeviceInfo],
    selected: &str,
) -> Result<AppWindow, String> {
    let app = app(v)?;
    let vms = fixtures::vms(infos);
    let sel = vms.iter().position(|d| d.name == selected).unwrap_or(0);
    app.set_tabs(models(vec![model::tab_vm(&vms[0])]));
    app.set_devices(models(vms));
    app.set_jobs(models(fixtures::jobs()));
    app.set_selected(sel as i32);
    set_budget(&app, infos, 32);
    Ok(app)
}

/// The device tab for `device` (0 = Pixel-ish 6.1) with the mock screen.
pub(crate) fn device_tab(v: Variant, device: usize) -> Result<AppWindow, String> {
    let app = populated(v)?;
    let devices = fixtures::devices();
    app.set_tabs(models(vec![
        model::tab_vm(&devices[0]),
        model::tab_vm(&devices[2]),
        model::tab_vm(&devices[1]),
    ]));
    app.set_active_tab(match device {
        0 => 0,
        2 => 1,
        _ => 2,
    });
    app.set_active_device(device as i32);
    app.set_player_mock(true);
    let lines = fixtures::log_lines();
    app.set_log_errors(1);
    app.set_log_last_error(crate::player::logcat::short(&lines[3]).into());
    app.set_log_summary("5 of 12,408 lines · 1 error".into());
    app.set_log_lines(models(lines));
    let mut w = crate::widgets::default_vm();
    w.battery_level = 64;
    w.wifi = true;
    w.mobile = true;
    w.signal = 3;
    w.phone_number = "+218 91 234 5678".into();
    w.sms_text = "Your courier is 4 min away".into();
    w.clipboard = "ORDER-4821".into();
    app.set_widgets(w);
    Ok(app)
}

/// The populated launcher with the fixture phones, phone `selected` picked.
fn with_phones(v: Variant, selected: i32) -> Result<AppWindow, String> {
    let app = populated(v)?;
    let phones: Vec<_> = fixtures::phones().iter().map(model::phone_vm).collect();
    app.set_phones(models(phones));
    app.set_selected_phone(selected);
    app.set_selected(-1);
    Ok(app)
}

/// A device's screen as the live preview shows it: a status bar, a coloured
/// header and rows, so a wrong size, crop or turn shows.
fn preview_frame() -> SharedPixelBuffer<Rgba8Pixel> {
    let mut frame = SharedPixelBuffer::<Rgba8Pixel>::new(100, 220);
    for (i, p) in frame.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i % 100, i / 100);
        *p = match y {
            0..10 => Rgba8Pixel::new(24, 32, 48, 255),
            10..60 => Rgba8Pixel::new(47, 91, 211, 255),
            _ if (y - 60) % 32 >= 8 && (10..90).contains(&x) => Rgba8Pixel::new(255, 255, 255, 255),
            _ => Rgba8Pixel::new(226, 230, 240, 255),
        };
    }
    frame
}

/// Launcher with the four sample devices, Pixel-ish 6.1 selected.
pub fn populated(v: Variant) -> Result<AppWindow, String> {
    let app = app(v)?;
    let devices = fixtures::devices();
    let tabs = vec![model::tab_vm(&devices[0])];
    app.set_devices(models(devices));
    app.set_jobs(models(fixtures::jobs()));
    app.set_tabs(models(tabs));
    app.set_selected(0);
    app.set_snapshots(models(fixtures::snapshots(RootMode::Magisk)));
    Ok(app)
}

pub fn cases() -> Vec<Case> {
    let mut cases = vec![
        Case {
            name: "launcher-first-run",
            render: |v| {
                let app = app(v)?;
                app.set_sdk_ready(false);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "launcher-populated",
            render: |v| shot(&populated(v)?, 1440, 900),
        },
        Case {
            name: "launcher-populated-1280",
            render: |v| shot(&populated(v)?, 1280, 800),
        },
        Case {
            // The live preview on in the device's picture (#203).
            name: "launcher-preview",
            render: |v| {
                let app = populated(v)?;
                app.set_preview_can(true);
                app.set_preview_on(true);
                app.set_preview_frame(slint::Image::from_rgba8(preview_frame()));
                app.set_preview_has_frame(true);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "launcher-empty",
            render: |v| shot(&app(v)?, 1440, 900),
        },
        Case {
            name: "launcher-error",
            render: |v| {
                let app = app(v)?;
                let mut infos = fixtures::device_infos();
                infos[1].device.status = jidr_core::DeviceStatus::Crashed {
                    reason: "emulator exited with code 1".into(),
                    log: None,
                };
                infos[0].device.root.health = jidr_core::RootHealth::Failed;
                app.set_devices(models(fixtures::vms(&infos)));
                app.set_selected(0);
                app.set_toast("Root failed: patch step timed out. The device is unchanged.".into());
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "create-google-apis",
            render: |v| create_sheet(v, false, false),
        },
        Case {
            name: "create-play-store",
            render: |v| create_sheet(v, true, false),
        },
        Case {
            name: "edit-device",
            render: |v| create_sheet(v, false, true),
        },
        Case {
            name: "palette",
            render: |v| {
                let app = populated(v)?;
                let items = palette::items(&fixtures::devices(), true);
                app.set_palette_items(models(items));
                app.set_palette_open(true);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "palette-filtered",
            render: |v| {
                let app = populated(v)?;
                let items = palette::filter(&palette::items(&fixtures::devices(), true), "tab");
                app.set_palette_query("tab".into());
                app.set_palette_items(models(items));
                app.set_palette_open(true);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "snapshots-manager",
            render: |v| {
                let app = populated(v)?;
                app.set_snapshots_open(true);
                app.set_snap_banner("Every snapshot remembers the root mode it was taken with. Pixel-ish 6.1 is Full root now, so all 2 can be restored. 4.5 GB in total.".into());
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "snapshots-refusal",
            render: |v| {
                let app = populated(v)?;
                app.set_snapshots(models(fixtures::snapshots(RootMode::None)));
                app.set_snapshots_open(true);
                app.set_snap_banner_warning(true);
                app.set_snap_banner("Pixel-ish 6.1 is Not rooted now. Snapshots taken with Full root can't be restored until Full root is set up again.".into());
                app.set_refuse_name("Clean install".into());
                app.set_refuse_snapshot_line("Taken with: Full root · Magisk 30.7".into());
                app.set_refuse_device_line("Not rooted".into());
                app.set_refuse_body("It was taken with Full root. Pixel-ish 6.1 is Not rooted now, so restoring it would bring back a root setup Jidr hasn't verified on this device.".into());
                app.set_refuse_hint("Set up Full root first, then restore. Snapshots taken while Not rooted restore as usual.".into());
                app.set_refuse_action("Set up Full root…".into());
                app.set_refuse_open(true);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "snapshots-save",
            render: |v| {
                let app = populated(v)?;
                app.set_snapshots_open(true);
                app.set_save_name("Before checkout test".into());
                let selected = app.get_selected() as usize;
                let device = app.get_devices().row_data(selected);
                app.set_save_device_name(device.map(|d| d.name).unwrap_or_default());
                app.set_save_root_kind(crate::RootKind::Full);
                app.set_save_root_tag("Taken with: Full root".into());
                app.set_save_hint("Its other snapshots are 2.1 and 2.4 GB.".into());
                app.set_save_open(true);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "player-running",
            render: |v| shot(&device_tab(v, 0)?, 1440, 900),
        },
        Case {
            name: "player-running-1280",
            render: |v| shot(&device_tab(v, 0)?, 1280, 800),
        },
        Case {
            name: "player-pixel-perfect",
            render: |v| {
                let app = device_tab(v, 0)?;
                app.set_player_pixel_perfect(true);
                app.set_player_scale(2.0);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "player-fullscreen",
            render: |v| {
                let app = device_tab(v, 0)?;
                app.set_player_fullscreen(true);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "player-fullscreen-reveal",
            render: |v| {
                let app = device_tab(v, 0)?;
                app.set_player_fullscreen(true);
                shot(&app, 1440, 900)?;
                // The pointer on the toolbar's edge reveals the chrome.
                let x = if v == Variant::Rtl { 2.0 } else { 1437.0 };
                app.window()
                    .dispatch_event(slint::platform::WindowEvent::PointerMoved {
                        position: slint::LogicalPosition::new(x, 450.0),
                    });
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "player-apk-drop",
            render: |v| {
                let app = device_tab(v, 0)?;
                let (t, b) = crate::player::drop::hover_text(
                    &crate::player::drop::DropAction::InstallApk("/x/shop-debug.apk".into()),
                    "Pixel-ish 6.1",
                );
                app.set_drop_title(t.into());
                app.set_drop_body(b.into());
                app.set_drop_hover(true);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "player-logcat",
            render: |v| {
                let app = device_tab(v, 0)?;
                app.set_logcat_open(true);
                app.set_log_level(0);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "player-overlay",
            render: |v| {
                let app = device_tab(v, 0)?;
                app.set_player_overlay(true);
                app.set_player_overlay_text(
                    "recv 60 fps · shown 60 fps · active 60 fps\nframe 800×1778 · age 5.4 ms · touch→frame 13.5 ms".into(),
                );
                app.set_player_panel_open(false);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "widgets-gps",
            render: |v| {
                let app = device_tab(v, 0)?;
                let mut w = app.get_widgets();
                w.gps_lat = "32.8954".into();
                w.gps_lon = "13.1802".into();
                w.gps_alt = "21".into();
                w.gps_bearing = "168".into();
                w.route_name = "tripoli-airport-run.gpx".into();
                w.route_active = true;
                w.route_progress = 0.38;
                w.route_speed = 1;
                w.route_text = "4.1 / 10.8 km · 6 min left at 2× · bearing 168°".into();
                app.set_widgets(w);
                let c = crate::widgets::gps::world_px(32.8954, 13.1802, crate::widgets::gps::ZOOM);
                app.set_gps_route_path(
                    crate::widgets::gps::route_path(
                        &[
                            (32.8990, 13.1720),
                            (32.8954, 13.1802),
                            (32.8925, 13.1830),
                            (32.8890, 13.1842),
                            (32.8850, 13.1880),
                        ],
                        c,
                    )
                    .into(),
                );
                app.set_player_panel_tab(1);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "widgets-network",
            render: |v| {
                let app = device_tab(v, 0)?;
                app.set_player_panel_tab(2);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "widgets-sensors",
            render: |v| {
                let app = device_tab(v, 0)?;
                app.set_player_panel_tab(3);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "widgets-more",
            render: |v| {
                let app = device_tab(v, 0)?;
                app.set_player_panel_tab(4);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "player-recording",
            render: |v| {
                let app = device_tab(v, 0)?;
                app.set_player_recording(true);
                app.set_player_record_text("Recording 1:24".into());
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "player-booting",
            render: |v| {
                let app = device_tab(v, 2)?;
                app.set_player_mock(false);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "player-stopped",
            render: |v| {
                let app = device_tab(v, 1)?;
                app.set_player_mock(false);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "setup-1-find-sdk",
            render: |v| setup(v, 1),
        },
        Case {
            name: "setup-2-license",
            render: |v| setup(v, 2),
        },
        Case {
            name: "setup-3-download",
            render: |v| setup(v, 3),
        },
        Case {
            name: "setup-4-first-device",
            render: |v| setup(v, 4),
        },
        Case {
            name: "settings-general",
            render: |v| settings_tab(v, 0),
        },
        Case {
            name: "settings-storage",
            render: |v| settings_tab(v, 1),
        },
        Case {
            name: "settings-agents",
            render: |v| settings_tab(v, 2),
        },
        Case {
            name: "settings-about",
            render: |v| settings_tab(v, settings::ABOUT_TAB),
        },
        Case {
            name: "settings-about-update",
            render: |v| {
                let w = settings_window(v, settings::ABOUT_TAB)?;
                let available = settings::update::Check::Available {
                    version: "0.2.0".into(),
                    url: String::new(),
                };
                let (status, label, url) =
                    settings::update::view(&available, "0.1.0", true, "https://github.com/x/y");
                w.set_update_status(status.into());
                w.set_update_label(label.into());
                w.set_update_url(url.into());
                shot(&w, 820, 700)
            },
        },
        Case {
            name: "settings-hosts",
            render: |v| {
                let w = settings_window(v, settings::hosts::TAB)?;
                w.set_hosts(models(fixtures::host_rows()));
                shot(&w, 820, 700)
            },
        },
        Case {
            name: "budget-fits",
            render: |v| shot(&with_budget(v, 64)?, 1440, 900),
        },
        Case {
            name: "budget-near",
            render: |v| shot(&with_budget(v, 32)?, 1440, 900),
        },
        Case {
            name: "budget-full",
            render: |v| shot(&with_budget(v, 24)?, 1440, 900),
        },
        Case {
            name: "launcher-hibernated",
            render: |v| {
                let app = launcher_with(v, &fixtures::hibernated_infos(), "Tablet 11")?;
                app.set_snapshots(models(Vec::new()));
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "launcher-pool",
            render: |v| {
                let app = launcher_with(v, &fixtures::pool_infos(), "Shop base 1")?;
                app.set_snapshots(models(Vec::new()));
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "start-exhausted",
            render: |v| {
                let app = with_budget(v, 24)?;
                app.set_selected(1);
                crate::launcher::set_exhausted(&app, "Tablet 11", &fixtures::exhausted());
                app.set_exhausted_open(true);
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "create-lean",
            render: |v| {
                let app = populated(v)?;
                let profiles = fixtures::profiles();
                let images = fixtures::system_images();
                app.set_profiles(models(device_form::profile_options(&profiles)));
                app.set_images(models(device_form::image_rows(&images, &[])));
                let mut form = device_form::new_form(&profiles, &images, &[], RootChoice::Shell);
                form.name = "Agent scratch".into();
                device_form::apply_lean(&mut form, &profiles)?;
                app.set_form(form);
                app.set_sheet_open(true);
                shot(&app, 1440, 900)
            },
        },
        // USB phones (#92): the Phones group empty (launcher-populated
        // shows it too), a ready phone, and one waiting for the RSA prompt.
        Case {
            name: "phones-empty",
            render: |v| {
                let app = populated(v)?;
                app.set_phones(models(Vec::new()));
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "phones-ready",
            render: |v| shot(&with_phones(v, 0)?, 1440, 900),
        },
        Case {
            name: "phones-unauthorized",
            render: |v| shot(&with_phones(v, 1)?, 1440, 900),
        },
        Case {
            // A section per host (#140): this Mac, a connected saved host
            // with its budget, and an unreachable one with Try again.
            name: "sidebar-hosts",
            render: |v| {
                let app = app(v)?;
                crate::app::render_at(&app, &fixtures::hosts_state(), &fixtures::clock());
                shot(&app, 1440, 900)
            },
        },
        Case {
            name: "launcher-reconnecting",
            render: |v| {
                let app = populated(v)?;
                app.set_conn(ConnState::Reconnecting);
                app.set_conn_text("Reconnecting to the daemon…".into());
                shot(&app, 1440, 900)
            },
        },
    ];
    cases.extend(crate::root::goldens::cases());
    cases
}

#[cfg(test)]
mod tests {
    use super::*;

    /// macOS keeps its window buttons at the top left in Arabic too.
    #[test]
    fn the_arabic_title_bar_leaves_room_for_the_window_buttons() {
        offscreen::init().unwrap();
        i18n::set(Lang::Ar);
        let library = populated(Variant::Light).unwrap();
        let player = device_tab(Variant::Light, 0).unwrap();
        for app in [library, player] {
            app.set_draw_lights(false);
            let buf = shot(&app, 1440, 900).unwrap();
            let px = |x: usize, y: usize| buf.as_slice()[y * 1440 + x];
            for (x, y) in (0..66).flat_map(|x| (0..43).map(move |y| (x, y))) {
                assert_eq!(px(x, y), px(0, 0), "something is drawn at {x}, {y}");
            }
        }
    }
}
