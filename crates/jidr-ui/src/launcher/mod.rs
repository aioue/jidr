//! Launcher wiring: selection, tabs, lifecycle actions (hibernate, Save as
//! base, the RAM-budget refusal), the create/edit sheet, the command
//! palette and the confirmation dialog.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use jidr_core::{ErrorCode, HardwareProfile, JidrResult, SystemImage};
use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};
use uuid::Uuid;

use crate::app::{Ctx, report, toast};
use crate::bridge::{Bridge, HostKey};
use crate::device_form;
use crate::i18n::tr;
use crate::licenses::{self, PendingLicense};
use crate::model::Exhausted;
use crate::{AppWindow, DeviceForm, PaletteItem, RootChoice};

pub(crate) fn models<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

pub fn wire(ctx: &Rc<Ctx>) {
    let app = &ctx.app;
    let weak = app.as_weak();

    let c = ctx.clone();
    app.on_select_device(move |i| {
        let key = c.device_id(i);
        {
            let mut st = c.state.borrow_mut();
            st.selected = key;
            st.selected_phone = None;
            st.phone_open = false;
            st.selected_sim = None;
            st.sim_open = false;
        }
        c.rerender();
        crate::phones::sync(&c);
        crate::simulators::sync(&c);
        crate::snapshots::load(&c);
    });

    let c = ctx.clone();
    app.on_open_device(move |i| {
        if let Some(key) = c.device_id(i) {
            open_tab(&c, key);
        }
    });

    let c = ctx.clone();
    app.on_select_tab(move |i| show_tab(&c, usize::try_from(i).ok()));

    let c = ctx.clone();
    app.on_close_tab(move |i| close_tab(&c, usize::try_from(i).ok()));

    let c = ctx.clone();
    app.on_shortcut(move |s| match s.as_str() {
        p if crate::player::shortcut(&c, p) => {}
        "library" => {
            c.state.borrow_mut().active = None;
            c.rerender();
        }
        "close-tab" => {
            let active = c.state.borrow().active;
            close_tab(&c, active);
        }
        t => {
            if let Some(n) = t.strip_prefix("tab-").and_then(|n| n.parse::<usize>().ok()) {
                let len = c.state.borrow().tabs.len();
                if n >= 1 && n <= len {
                    show_tab(&c, Some(n - 1));
                }
            }
        }
    });

    let c = ctx.clone();
    app.on_start_device(move |i| {
        if let Some((_, id)) = c.device_id(i) {
            start(&c, id);
        }
    });

    let c = ctx.clone();
    app.on_stop_device(move |i| {
        if let Some((_, id)) = c.device_id(i) {
            stop(&c, id);
        }
    });

    let c = ctx.clone();
    app.on_hibernate_device(move |i| {
        if let Some((_, id)) = c.device_id(i) {
            hibernate(&c, id);
        }
    });

    let c = ctx.clone();
    app.on_save_base(move |i| {
        if let Some((_, id)) = c.device_id(i) {
            save_as_base(&c, id);
        }
    });

    let c = ctx.clone();
    app.on_exhausted_hibernate(move || {
        let Some((id, x)) = c.pending_exhausted.borrow_mut().take() else {
            return;
        };
        let picks = x.picks();
        let names: Vec<String> = x
            .hibernate_candidates
            .iter()
            .filter(|d| picks.contains(&d.id))
            .map(|d| d.name.clone())
            .collect();
        // The budget is the refused device's host's: hibernate there.
        let Some(bridge) = c.bridge_of(id) else {
            return;
        };
        let w = c.app.as_weak();
        toast(&w, tr!("Hibernating {} to make room", names.join(", ")));
        let b2 = bridge.clone();
        hibernate_all(&bridge, picks, move |r| match r {
            Ok(()) => start_device(&b2, &w, id, false),
            Err(e) => toast(&w, e.message),
        });
    });

    let c = ctx.clone();
    app.on_exhausted_force(move || {
        let Some((id, _)) = c.pending_exhausted.borrow_mut().take() else {
            return;
        };
        if let Some(b) = c.bridge_of(id) {
            start_device(&b, &c.app.as_weak(), id, true);
        }
    });

    let c = ctx.clone();
    app.on_exhausted_cancel(move || {
        c.pending_exhausted.borrow_mut().take();
    });

    let c = ctx.clone();
    let w = weak.clone();
    app.on_cancel_job(move |i| {
        let job = {
            let st = c.state.borrow();
            usize::try_from(i)
                .ok()
                .and_then(|i| st.local().jobs.get(i))
                .map(|j| j.id)
        };
        if let Some(job) = job {
            c.bridges.local().call(
                "jobs.cancel",
                json!({ "job": job }),
                report(&w, tr!("Cancelled")),
            );
        }
    });

    let c = ctx.clone();
    let w = weak.clone();
    app.on_verify_root(move |i| {
        if let Some((_, id)) = c.device_id(i)
            && let Some(b) = c.bridge_of(id)
        {
            b.run(
                "root.verify",
                json!({ "device": id }),
                |_| {},
                report(&w, tr!("Root verified")),
            );
        }
    });

    let c = ctx.clone();
    app.on_revert_root(move |i| {
        let Some((_, id)) = c.device_id(i) else { return };
        let name = c.info(id).map(|d| d.device.name).unwrap_or_default();
        let c2 = c.clone();
        confirm(
            &c,
            &tr!("Revert {} to unrooted?", name),
            &tr!("Removes root and cold boots the device (about 40 s). Apps and data stay. Snapshots taken with root can't be restored until root is set up again."),
            &tr!("Revert"),
            move || {
                let Some(b) = c2.bridge_of(id) else { return };
                let w = c2.app.as_weak();
                b.run(
                    "root.set",
                    json!({ "device": id, "mode": "none" }),
                    |_| {},
                    report(&w, &tr!("Reverted {} to unrooted", name)),
                );
            },
        );
    });

    let c = ctx.clone();
    app.on_more_device(move |i| {
        // The palette, narrowed to this device, lists everything it can do.
        let name = c
            .device_id(i)
            .and_then(|(_, id)| c.info(id))
            .map(|d| d.device.name)
            .unwrap_or_default();
        open_palette(&c, &name);
    });

    let c = ctx.clone();
    app.on_new_device(move || new_device(&c));

    let c = ctx.clone();
    app.on_cancel_form(move || {
        c.app.set_sheet_open(false);
        c.catalog.borrow_mut().editing = None;
    });

    let c = ctx.clone();
    app.on_form_image_changed(move |i| {
        let mut form = c.app.get_form();
        let preferred = c.prefs.borrow().root_choice();
        let cat = c.catalog.borrow();
        if let Some(img) = usize::try_from(i).ok().and_then(|i| cat.images.get(i)) {
            if !img.image.allows_adb_root() && form.root == RootChoice::Shell {
                form.root = RootChoice::None;
            } else if img.image.allows_adb_root() && form.root == RootChoice::None {
                form.root = device_form::default_root(Some(img), preferred);
            }
        }
        form.image = i;
        c.app.set_form(form);
    });

    let c = ctx.clone();
    app.on_form_profile_changed(move |mut form, i| {
        if let Ok(i) = usize::try_from(i) {
            device_form::apply_profile(&mut form, &c.catalog.borrow().profiles, i);
        }
        form
    });

    let c = ctx.clone();
    app.on_form_lean(move |mut form| {
        if let Err(e) = device_form::apply_lean(&mut form, &c.catalog.borrow().profiles) {
            form.error = e.into();
        }
        form
    });

    let c = ctx.clone();
    app.on_submit_form(move |form| submit(&c, form));

    let c = ctx.clone();
    app.on_license_accept(move || {
        let Some(PendingInstall {
            licenses: lics,
            image,
            then,
        }) = PENDING_INSTALL.with(|p| p.borrow_mut().take())
        else {
            return;
        };
        let bridge = c.bridges.local().clone();
        let w = c.app.as_weak();
        let b = bridge.clone();
        licenses::accept_all(bridge, lics, move |r| match r {
            Ok(()) => run_install(b, w, image, then),
            Err(e) => toast(&w, e.message),
        });
    });
    // Declined: nothing downloads.
    app.on_license_cancel(|| {
        PENDING_INSTALL.with(|p| p.borrow_mut().take());
    });

    let c = ctx.clone();
    app.on_open_palette(move || open_palette(&c, ""));

    let c = ctx.clone();
    app.on_palette_query_changed(move |q| {
        let all = palette_items(&c);
        c.app
            .set_palette_items(models(crate::palette::filter(&all, &q)));
    });

    let c = ctx.clone();
    app.on_palette_run(move |item| run_palette(&c, &item));

    let c = ctx.clone();
    app.on_confirm_ok(move || {
        if let Some(f) = c.pending_confirm.borrow_mut().take() {
            f();
        }
    });

    let c = ctx.clone();
    app.on_open_settings(move || crate::settings::open(&c, 0));

    let c = ctx.clone();
    app.on_setup_sdk(move || crate::wizard::open(&c));
    let c = ctx.clone();
    app.on_use_existing_sdk(move || crate::wizard::open(&c));

    let w = weak.clone();
    app.on_drag_window(move || {
        if let Some(app) = w.upgrade() {
            use slint::winit_030::WinitWindowAccessor;
            app.window().with_winit_window(|win| {
                let _ = win.drag_window();
            });
        }
    });
}

/// Opens (or brings to the front) the tab of the device `key` (its host and id).
pub fn open_tab(c: &Rc<Ctx>, key: (HostKey, Uuid)) {
    {
        let mut st = c.state.borrow_mut();
        st.selected = Some(key.clone());
        let pos = match st.tabs.iter().position(|t| *t == key) {
            Some(p) => p,
            None => {
                st.tabs.push(key);
                st.tabs.len() - 1
            }
        };
        st.active = Some(pos);
    }
    c.rerender();
    // The Library shows this device when the person goes back.
    crate::snapshots::load(c);
}

/// Brings an open tab to the front. Its device is the selected one too: the
/// snapshot actions in the tab act on the selection.
fn show_tab(c: &Rc<Ctx>, i: Option<usize>) {
    let key = i.and_then(|i| c.state.borrow().tabs.get(i).cloned());
    match key {
        Some(key) => open_tab(c, key),
        None => {
            c.state.borrow_mut().active = None;
            c.rerender();
        }
    }
}

fn close_tab(c: &Rc<Ctx>, i: Option<usize>) {
    {
        let mut st = c.state.borrow_mut();
        if let Some(i) = i
            && i < st.tabs.len()
        {
            st.tabs.remove(i);
        }
        st.active = None;
    }
    c.rerender();
}

/// Starts (or resumes) a device. A start past the RAM budget opens the
/// `resource_exhausted` dialog instead of a toast (D42).
pub fn start(c: &Rc<Ctx>, id: Uuid) {
    if let Some(b) = c.bridge_of(id) {
        start_device(&b, &c.app.as_weak(), id, false);
    }
}

/// `device.start` from any thread; `force` starts past the budget.
pub fn start_device(bridge: &Bridge, w: &Weak<AppWindow>, id: Uuid, force: bool) {
    let mut params = json!({ "device": id });
    if force {
        params["force"] = json!(true);
    }
    let w = w.clone();
    bridge.run(
        "device.start",
        params,
        |_| {},
        move |r| {
            if let Some(x) = exhausted(&r) {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(c) = crate::app::ctx() {
                        show_exhausted(&c, id, x);
                    }
                });
            } else {
                report(&w, "")(r);
            }
        },
    );
}

/// The details of a `resource_exhausted` refusal, if that's what `r` is.
pub fn exhausted(r: &JidrResult<Value>) -> Option<Exhausted> {
    match r {
        Err(e) if e.code == ErrorCode::ResourceExhausted => {
            e.data.clone().and_then(|d| serde_json::from_value(d).ok())
        }
        _ => None,
    }
}

/// Opens the "not enough RAM" dialog for a refused start of `id`.
pub fn show_exhausted(c: &Rc<Ctx>, id: Uuid, x: Exhausted) {
    let name = c.info(id).map(|d| d.device.name).unwrap_or_default();
    set_exhausted(&c.app, &name, &x);
    *c.pending_exhausted.borrow_mut() = Some((id, x));
    c.app.set_exhausted_open(true);
}

/// Fills the dialog's view model (also used by the goldens).
pub fn set_exhausted(app: &AppWindow, name: &str, x: &Exhausted) {
    let picks = x.picks();
    let first = x
        .hibernate_candidates
        .iter()
        .find(|d| picks.contains(&d.id))
        .map(|d| d.name.clone())
        .unwrap_or_default();
    app.set_exhausted_name(name.into());
    app.set_exhausted_need(crate::model::ram_gb(x.needed_mb).into());
    app.set_exhausted_free(crate::model::ram_gb(x.free_mb()).into());
    app.set_exhausted_budget(crate::model::ram_gb(x.budget_mb).into());
    app.set_exhausted_rows(models(x.rows()));
    app.set_exhausted_picks(picks.len() as i32);
    app.set_exhausted_first_pick(first.into());
}

/// Hibernates `ids` one after another, then calls `done`.
fn hibernate_all(
    bridge: &Arc<Bridge>,
    mut ids: Vec<Uuid>,
    done: impl FnOnce(JidrResult<()>) + Send + 'static,
) {
    if ids.is_empty() {
        return done(Ok(()));
    }
    let next = ids.remove(0);
    let b = bridge.clone();
    bridge.run(
        "device.hibernate",
        json!({ "device": next }),
        |_| {},
        move |r| match r {
            Ok(_) => hibernate_all(&b, ids, done),
            Err(e) => done(Err(e)),
        },
    );
}

/// `device.hibernate`: saves the whole state and frees its RAM.
pub fn hibernate(c: &Rc<Ctx>, id: Uuid) {
    let Some(b) = c.bridge_of(id) else { return };
    let name = c.info(id).map(|d| d.device.name).unwrap_or_default();
    let w = c.app.as_weak();
    b.run(
        "device.hibernate",
        json!({ "device": id }),
        |_| {},
        report(&w, tr!("Hibernated {}", name)),
    );
}

/// `base.create` from a running device, after a confirmation.
pub fn save_as_base(c: &Rc<Ctx>, id: Uuid) {
    let Some(info) = c.info(id) else { return };
    let name = info.device.name.clone();
    // The base is made on the device's host: its names are the ones taken.
    let taken: Vec<String> = {
        let st = c.state.borrow();
        let host = st.host_of(id).unwrap_or(HostKey::Local);
        st.devices()
            .filter(|(h, _)| **h == host)
            .map(|(_, d)| d.device.name.clone())
            .collect()
    };
    let base = device_form::free_name(&format!("{name} base"), &taken);
    let c2 = c.clone();
    confirm_with(
        c,
        &tr!("Save {} as a base?", name),
        &tr!(
            "Agents lease throwaway clones of a base with pool.get. {} stops, and “{}” becomes a read-only copy of it, animations off.",
            name,
            base
        ),
        &tr!("Save as base"),
        false,
        move || {
            let Some(b) = c2.bridge_of(id) else { return };
            let w = c2.app.as_weak();
            b.run(
                "base.create",
                json!({ "from_device": id, "name": base }),
                |_| {},
                report(&w, tr!("Saved {} as a base", base)),
            );
        },
    );
}

pub fn stop(c: &Rc<Ctx>, id: Uuid) {
    let Some(b) = c.bridge_of(id) else { return };
    let w = c.app.as_weak();
    b.call("device.stop", json!({ "device": id }), move |r| match r {
        Ok(v) => {
            if let Some(text) = state_not_saved(&v) {
                toast(&w, text);
            }
        }
        Err(e) => toast(&w, e.message),
    });
}

/// What to say when a `device.stop` ended the emulator before it had saved.
fn state_not_saved(stopped: &serde_json::Value) -> Option<String> {
    let name = stopped["name"].as_str().unwrap_or_default();
    (stopped["state_saved"] == false).then(|| {
        tr!(
            "{}'s state was not saved; the next start is a cold boot",
            name
        )
    })
}

/// Shows the confirmation dialog; `ok` runs on confirm.
pub fn confirm(c: &Rc<Ctx>, title: &str, body: &str, action: &str, ok: impl Fn() + 'static) {
    confirm_with(c, title, body, action, true, ok);
}

/// [`confirm`] with a non-destructive (primary) action button.
pub fn confirm_with(
    c: &Rc<Ctx>,
    title: &str,
    body: &str,
    action: &str,
    destructive: bool,
    ok: impl Fn() + 'static,
) {
    *c.pending_confirm.borrow_mut() = Some(Box::new(ok));
    c.app.set_confirm_title(title.into());
    c.app.set_confirm_body(body.into());
    c.app.set_confirm_action(action.into());
    c.app.set_confirm_destructive(destructive);
    c.app.set_confirm_open(true);
}

/// Loads `bridge`'s host's profiles and images, then calls `then` on the
/// UI thread.
fn load_catalog(c: &Rc<Ctx>, bridge: Arc<Bridge>, then: impl FnOnce(&Rc<Ctx>) + 'static) {
    let b2 = bridge.clone();
    let c2 = c.clone();
    let token = crate::app::defer(
        move |(profiles, images): (Vec<HardwareProfile>, Vec<SystemImage>)| {
            {
                let mut cat = c2.catalog.borrow_mut();
                cat.profiles = profiles;
                cat.images = device_form::sorted_images(&images);
            }
            then(&c2);
        },
    );
    bridge.call("profile.list", json!({}), move |p| {
        let profiles: Vec<HardwareProfile> = p
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        b2.call("image.list", json!({}), move |i| {
            let images: Vec<SystemImage> = i
                .ok()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            crate::app::fire(token, (profiles, images));
        });
    });
}

/// The create sheet: a new device on this machine.
fn new_device(c: &Rc<Ctx>) {
    open_create_sheet(c, None);
}

/// The create sheet with what was chosen in Setup ("More options…");
/// `image` is the package Setup showed.
pub(crate) fn new_device_with(c: &Rc<Ctx>, setup: DeviceForm, image: Option<String>) {
    open_create_sheet(c, Some((setup, image)));
}

/// `form` (the sheet's defaults) with Setup's name, profile, root mode,
/// "start after" and Android version.
fn carry_over(
    mut form: DeviceForm,
    setup: &DeviceForm,
    image: Option<&str>,
    profiles: &[HardwareProfile],
    images: &[SystemImage],
) -> DeviceForm {
    form.name = setup.name.clone();
    form.root = setup.root;
    form.start_after = setup.start_after;
    if let Ok(i) = usize::try_from(setup.profile) {
        device_form::apply_profile(&mut form, profiles, i);
    }
    if let Some(i) = images
        .iter()
        .position(|i| Some(i.image.package().as_str()) == image)
    {
        form.image = i32::try_from(i).unwrap_or_default();
    }
    form
}

fn open_create_sheet(c: &Rc<Ctx>, setup: Option<(DeviceForm, Option<String>)>) {
    load_catalog(c, c.bridges.local().clone(), move |c| {
        let taken: Vec<String> = c
            .state
            .borrow()
            .local()
            .devices
            .iter()
            .map(|d| d.device.name.clone())
            .collect();
        let preferred = c.prefs.borrow().root_choice();
        let jobs = c.state.borrow().local().jobs.clone();
        let cat = c.catalog.borrow();
        let mut form = device_form::new_form(&cat.profiles, &cat.images, &taken, preferred);
        if let Some((setup, image)) = &setup {
            form = carry_over(form, setup, image.as_deref(), &cat.profiles, &cat.images);
        }
        c.app
            .set_profiles(models(device_form::profile_options(&cat.profiles)));
        c.app
            .set_images(models(device_form::image_rows(&cat.images, &jobs)));
        c.app.set_form(form);
        c.app.set_sheet_open(true);
        drop(cat);
        c.catalog.borrow_mut().editing = None;
    });
}

pub fn edit_device(c: &Rc<Ctx>, id: Uuid) {
    let Some(b) = c.bridge_of(id) else { return };
    load_catalog(c, b, move |c| {
        let Some(info) = c.info(id) else { return };
        let global = c.prefs.borrow().auto_hibernate_minutes;
        let hib = device_form::HibernateChoices::device(global, info.device.auto_hibernate_minutes);
        let cat = c.catalog.borrow();
        c.app
            .set_profiles(models(device_form::profile_options(&cat.profiles)));
        c.app
            .set_form(device_form::edit_form(&info, &cat.profiles, &hib));
        c.app.set_hibernate_options(models(hib.options.clone()));
        c.app.set_sheet_open(true);
        drop(cat);
        let mut cat = c.catalog.borrow_mut();
        cat.editing = Some(id);
        cat.hibernate = hib;
    });
}

fn set_form_error(c: &Rc<Ctx>, msg: String) {
    let mut f = c.app.get_form();
    f.error = msg.into();
    c.app.set_form(f);
}

fn submit(c: &Rc<Ctx>, form: DeviceForm) {
    let editing = c.catalog.borrow().editing;
    let w = c.app.as_weak();
    if let Some(id) = editing {
        let (Some(info), Some(b)) = (c.info(id), c.bridge_of(id)) else {
            return;
        };
        let params = device_form::edit_params(&form, &info, &c.catalog.borrow().hibernate);
        match params {
            Err(e) => set_form_error(c, e),
            Ok(params) => {
                c.app.set_sheet_open(false);
                // 9e: a changed root mode runs `root.set` (Full root opens
                // the Root sheet).
                let mode = crate::root::mode_of(form.root);
                let changed = mode != info.device.root.mode;
                let saved = report(&w, &tr!("Saved {}", form.name));
                b.call("device.edit", params, move |r| {
                    let ok = r.is_ok();
                    saved(r);
                    if ok && changed {
                        crate::root::start_later(id, mode);
                    }
                });
            }
        }
        return;
    }
    let cat = c.catalog.borrow();
    let params = match device_form::create_params(&form, &cat.profiles, &cat.images) {
        Ok(p) => p,
        Err(e) => {
            drop(cat);
            return set_form_error(c, e);
        }
    };
    let image = usize::try_from(form.image)
        .ok()
        .and_then(|i| cat.images.get(i))
        .cloned();
    drop(cat);
    c.app.set_sheet_open(false);
    let bridge = c.bridges.local().clone();
    let start = form.start_after;
    let name = form.name.to_string();
    let next = after_create(form.root, start);
    // A missing image is downloaded first (a job, shown in the sidebar).
    let create = move |bridge: std::sync::Arc<crate::bridge::Bridge>,
                       w: slint::Weak<crate::AppWindow>| {
        let b2 = bridge.clone();
        bridge.call("device.create", params, move |r| match r {
            Ok(dev) => {
                toast(&w, tr!("Created {}", name));
                run_after_create(next, &dev, &b2, &w);
            }
            Err(e) => toast(&w, e.message),
        });
    };
    match image {
        Some(img) if img.installed_in.is_none() => {
            install_image(bridge, w, img.image.package(), Box::new(create));
        }
        _ => create(bridge, w),
    }
}

/// What follows `device.create`, for the New Device sheet and Setup alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterCreate {
    /// 9e: `root.set magisk`, which boots the device and opens the Root
    /// sheet, instead of a plain start.
    FullRoot,
    Start,
    Nothing,
}

pub(crate) fn after_create(root: RootChoice, start: bool) -> AfterCreate {
    if crate::root::mode_of(root) == jidr_core::RootMode::Magisk {
        AfterCreate::FullRoot
    } else if start {
        AfterCreate::Start
    } else {
        AfterCreate::Nothing
    }
}

/// Runs `next` for the device `device.create` answered with.
pub(crate) fn run_after_create(
    next: AfterCreate,
    dev: &Value,
    bridge: &Bridge,
    w: &Weak<AppWindow>,
) {
    let Some(id) = dev
        .get("id")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
    else {
        return;
    };
    match next {
        AfterCreate::FullRoot => crate::root::start_later(id, jidr_core::RootMode::Magisk),
        AfterCreate::Start => start_device(bridge, w, id, false),
        AfterCreate::Nothing => {}
    }
}

/// What runs once a downloaded image is installed.
type Then = Box<dyn FnOnce(Arc<Bridge>, Weak<AppWindow>) + Send>;

/// An image download waiting for Google's license (#120).
struct PendingInstall {
    licenses: Vec<PendingLicense>,
    image: String,
    then: Then,
}

thread_local! {
    /// The download the license dialog is open for.
    static PENDING_INSTALL: RefCell<Option<PendingInstall>> = const { RefCell::new(None) };
}

/// Downloads `image`, first asking for every license the install will check
/// (the image's, and the tools' when no SDK has them), then runs `then`.
fn install_image(bridge: Arc<Bridge>, w: Weak<AppWindow>, image: String, then: Then) {
    let b = bridge.clone();
    bridge.call("sdk.status", json!({}), move |status| {
        // Unknown: ask for the tools' license too. Extra consent is never implied.
        let needs_tools = status.map(|s| licenses::needs_tools(&s)).unwrap_or(true);
        let pkgs = licenses::install_packages(needs_tools, Some(&image));
        let b2 = b.clone();
        b.call(
            "sdk.licenses",
            json!({ "packages": pkgs }),
            move |r| match r.and_then(licenses::parse) {
                Ok(lics) if lics.is_empty() => run_install(b2, w, image, then),
                Ok(lics) => ask_license(
                    w,
                    PendingInstall {
                        licenses: lics,
                        image,
                        then,
                    },
                ),
                Err(e) => toast(&w, e.message),
            },
        );
    });
}

/// Opens the license dialog for `pending` (hops to the UI thread).
fn ask_license(w: Weak<AppWindow>, pending: PendingInstall) {
    let _ = slint::invoke_from_event_loop(move || {
        let Some(app) = w.upgrade() else { return };
        app.set_license_title(licenses::title(&pending.licenses).into());
        app.set_license_text(licenses::text(&pending.licenses).into());
        app.set_license_read(false);
        app.set_license_open(true);
        PENDING_INSTALL.with(|p| *p.borrow_mut() = Some(pending));
    });
}

fn run_install(bridge: Arc<Bridge>, w: Weak<AppWindow>, image: String, then: Then) {
    let b = bridge.clone();
    bridge.run(
        "image.install",
        json!({ "image": &image }),
        |_| {},
        move |r| match r {
            Ok(_) => then(b, w),
            Err(e) => {
                // A license the check above didn't know of: ask, don't dead-end.
                let lics = licenses::from_error(&e);
                if lics.is_empty() {
                    toast(&w, e.message);
                } else {
                    ask_license(
                        w,
                        PendingInstall {
                            licenses: lics,
                            image,
                            then,
                        },
                    );
                }
            }
        },
    );
}

fn palette_items(c: &Rc<Ctx>) -> Vec<PaletteItem> {
    use slint::Model;
    let devices: Vec<_> = c.app.get_devices().iter().collect();
    crate::palette::items(&devices, c.app.get_sdk_ready())
}

fn open_palette(c: &Rc<Ctx>, query: &str) {
    let all = palette_items(c);
    c.app.set_palette_query(query.into());
    c.app
        .set_palette_items(models(crate::palette::filter(&all, query)));
    c.app.set_palette_open(true);
}

fn run_palette(c: &Rc<Ctx>, item: &PaletteItem) {
    let action = item.action.to_string();
    let (verb, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
    // A saved host's device is listed as `<id>@<host>` (`app::tab_id`).
    let id = Uuid::parse_str(arg.split('@').next().unwrap_or(arg)).ok();
    match (verb, id) {
        ("open", Some(id)) => {
            let host = c.state.borrow().host_of(id).unwrap_or(HostKey::Local);
            open_tab(c, (host, id));
        }
        ("start", Some(id)) => start(c, id),
        ("stop", Some(id)) => stop(c, id),
        ("hibernate", Some(id)) => hibernate(c, id),
        ("base", Some(id)) => save_as_base(c, id),
        ("edit", Some(id)) => edit_device(c, id),
        ("new", _) => new_device(c),
        ("setup", _) => crate::wizard::open(c),
        ("settings", _) => {
            let tab = match arg {
                "agents" => 2,
                "hosts" => crate::settings::hosts::TAB,
                _ => 0,
            };
            crate::settings::open(c, tab);
        }
        ("appearance", _) => {
            let dark = c.app.global::<crate::Theme>().get_dark();
            c.prefs.borrow_mut().appearance = if dark { 1 } else { 2 };
            let _ = c.prefs.borrow().save(&c.paths.data);
            c.apply_appearance();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stop_that_lost_the_state_says_so() {
        let said = state_not_saved(&json!({ "name": "Pixel", "state_saved": false }));
        assert!(said.unwrap().contains("Pixel"));
        for stopped in [
            json!({ "name": "Pixel", "state_saved": true }),
            json!({ "name": "Pixel" }),
        ] {
            assert_eq!(state_not_saved(&stopped), None);
        }
    }

    /// "More options…" in Setup had no handler; it opens the sheet with
    /// what Setup showed.
    #[test]
    fn the_sheet_takes_setups_choices() {
        let profiles = crate::fixtures::profiles();
        let images = device_form::sorted_images(&crate::fixtures::system_images());
        let base = device_form::new_form(&profiles, &images, &[], RootChoice::Shell);
        let mut setup = base.clone();
        setup.name = "From setup".into();
        setup.root = RootChoice::Full;
        setup.start_after = false;
        setup.profile = 1;
        let package = images[1].image.package();
        let form = carry_over(base, &setup, Some(&package), &profiles, &images);
        assert_eq!(form.name, "From setup");
        assert_eq!(form.root, RootChoice::Full);
        assert!(!form.start_after);
        assert_eq!((form.profile, form.image), (1, 1));
        assert_eq!(form.cpus, profiles[1].cpus.to_string());
    }
}
