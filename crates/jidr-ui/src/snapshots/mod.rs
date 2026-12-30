//! Snapshot manager (Phase 10b): `snapshot.*` for the selected device,
//! thumbnails from the emulator's snapshot folders, D29 refusals.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use chrono::{DateTime, Utc};
use jidr_core::RootMode;
use serde_json::{Value, json};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use uuid::Uuid;

use crate::app::{Ctx, report, toast};
use crate::bridge::HostKey;
use crate::i18n::{tr, trn};
use crate::model::{self, Clock};
use crate::{RootKind, SnapshotVm};

pub fn mode_name(m: RootMode) -> String {
    model::root_mode_name(m)
}

fn root_kind(m: RootMode) -> RootKind {
    match m {
        RootMode::None => RootKind::None,
        RootMode::Adb => RootKind::Shell,
        RootMode::Magisk => RootKind::Full,
    }
}

/// One row of `snapshot.list`.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub quick_boot: bool,
    pub root_mode: Option<RootMode>,
    pub magisk: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub size: u64,
    pub thumbnail: Option<String>,
    pub restorable: bool,
}

pub fn parse(v: &Value) -> Vec<Entry> {
    v.get("snapshots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|s| Entry {
            name: s["name"].as_str().unwrap_or_default().to_string(),
            quick_boot: s["quick_boot"].as_bool().unwrap_or(false),
            root_mode: serde_json::from_value(s["root_mode"].clone()).ok(),
            magisk: s["magisk_version"].as_str().map(str::to_string),
            created_at: serde_json::from_value(s["created_at"].clone()).ok(),
            size: s["size_bytes"].as_u64().unwrap_or(0),
            thumbnail: s["thumbnail"].as_str().map(str::to_string),
            restorable: s["restorable"].as_bool().unwrap_or(true),
        })
        .collect()
}

/// Quick boot last, newest named snapshots first.
pub fn sorted(mut v: Vec<Entry>) -> Vec<Entry> {
    v.sort_by(|a, b| {
        a.quick_boot
            .cmp(&b.quick_boot)
            .then(a.created_at.cmp(&b.created_at))
    });
    v
}

fn thumbnail(path: &str) -> Option<Image> {
    let bytes = std::fs::read(Path::new(path)).ok()?;
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut r = dec.read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some(Image::from_rgba8(
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&buf, info.width, info.height),
    ))
}

pub fn vm(e: &Entry, clock: &Clock) -> SnapshotVm {
    let thumb = e.thumbnail.as_deref().and_then(thumbnail);
    SnapshotVm {
        name: if e.quick_boot {
            tr!("Quick boot").into()
        } else {
            e.name.clone().into()
        },
        tag: match e.root_mode {
            Some(m) => tr!("Taken with: {}", mode_name(m)),
            None => tr!("Not tagged"),
        }
        .into(),
        root: e.root_mode.map(root_kind).unwrap_or(RootKind::None),
        auto: e.quick_boot,
        size: if e.size > 0 {
            model::gb(e.size)
        } else {
            String::new()
        }
        .into(),
        when: e
            .created_at
            .map(|t| model::short_date(clock.local(t)))
            .unwrap_or_default()
            .into(),
        refused: !e.restorable,
        has_thumb: thumb.is_some(),
        thumb: thumb.unwrap_or_default(),
    }
}

/// The banner above the cards.
pub fn banner(device: &str, mode: RootMode, entries: &[Entry]) -> (String, bool) {
    let named: Vec<&Entry> = entries.iter().filter(|e| !e.quick_boot).collect();
    let refused: Vec<&Entry> = named.iter().copied().filter(|e| !e.restorable).collect();
    let total: u64 = named.iter().map(|e| e.size).sum();
    if let Some(r) = refused.first() {
        let other = r
            .root_mode
            .map(mode_name)
            .unwrap_or_else(|| tr!("another root mode"));
        return (
            tr!(
                "{0} is {1} now. Snapshots taken with {2} can't be restored until {2} is set up again.",
                device,
                mode_name(mode),
                other
            ),
            true,
        );
    }
    if named.is_empty() {
        return (String::new(), false);
    }
    (
        trn!(
            "Every snapshot remembers the root mode it was taken with. {} is {} now, so it can be restored. {} in total.",
            "Every snapshot remembers the root mode it was taken with. {} is {} now, so all {n} can be restored. {} in total.",
            named.len(),
            device,
            mode_name(mode),
            model::gb(total)
        ),
        false,
    )
}

thread_local! {
    /// The cards shown, with the device they were listed from.
    static ENTRIES: std::cell::RefCell<(Option<Uuid>, Vec<Entry>)> =
        const { std::cell::RefCell::new((None, Vec::new())) };
}

thread_local! {
    /// The device and root mode "Set up …" in the open refused-restore dialog
    /// is for, and the device the open save sheet saves. The tabs stay
    /// clickable behind both, and a click there selects another device.
    static REFUSED: Cell<Option<(Uuid, RootMode)>> = const { Cell::new(None) };
    static SAVING: Cell<Option<Uuid>> = const { Cell::new(None) };
}

/// The loaded entries, only if they are `device`'s: an action never takes a
/// name from another device's list.
fn entries(device: Uuid) -> Vec<Entry> {
    ENTRIES.with(|e| {
        let (of, list) = &*e.borrow();
        if *of == Some(device) {
            list.clone()
        } else {
            Vec::new()
        }
    })
}

fn selected(ctx: &Ctx) -> Option<(Uuid, String, RootMode, bool, Option<String>)> {
    let st = ctx.state.borrow();
    let (host, id) = st.selected.clone().or_else(|| {
        st.local()
            .devices
            .first()
            .map(|d| (HostKey::Local, d.device.id))
    })?;
    let d = st.device(&host, id)?;
    Some((
        id,
        d.device.name.clone(),
        d.device.root.mode,
        matches!(d.device.status, jidr_core::DeviceStatus::Running),
        d.device.root.magisk_version.clone(),
    ))
}

/// Loads the selected device's snapshots into the window.
pub fn load(ctx: &Rc<Ctx>) {
    let Some((id, name, mode, running, _)) = selected(ctx) else {
        return;
    };
    let Some(b) = ctx.bridge_of(id) else { return };
    ctx.app.set_snap_can_save(running);
    // Another device's cards go at once, not when this list arrives.
    if ENTRIES.with(|e| e.borrow().0) != Some(id) {
        ctx.app.set_snapshots(ModelRc::default());
        ctx.app.set_snap_banner(Default::default());
        ENTRIES.with(|e| *e.borrow_mut() = (Some(id), Vec::new()));
    }
    let token = crate::app::defer(move |r: jidr_core::JidrResult<Value>| {
        let Some(c) = crate::app::ctx() else { return };
        // Still the same device?
        if selected(&c).map(|s| s.0) != Some(id) {
            return;
        }
        let entries = sorted(r.map(|v| parse(&v)).unwrap_or_default());
        let clock = Clock::system();
        let vms: Vec<SnapshotVm> = entries.iter().map(|e| vm(e, &clock)).collect();
        let (text, warn) = banner(&name, mode, &entries);
        c.app.set_snapshots(ModelRc::new(VecModel::from(vms)));
        c.app.set_snap_banner(text.into());
        c.app.set_snap_banner_warning(warn);
        ENTRIES.with(|e| *e.borrow_mut() = (Some(id), entries));
    });
    b.call("snapshot.list", json!({ "device": id }), move |r| {
        crate::app::fire(token, r)
    });
}

fn entry(ctx: &Ctx, i: i32) -> Option<Entry> {
    let (id, ..) = selected(ctx)?;
    entries(id).into_iter().nth(usize::try_from(i).ok()?)
}

pub fn wire(ctx: &Rc<Ctx>) {
    let c = ctx.clone();
    ctx.app.on_manage_snapshots(move |_| {
        c.app.set_snapshots_open(true);
        load(&c);
    });

    let c = ctx.clone();
    ctx.app.on_restore_snapshot(move |_, i| {
        let Some(e) = entry(&c, i) else { return };
        let Some((id, name, mode, running, _)) = selected(&c) else { return };
        if !e.restorable {
            let other = e.root_mode.unwrap_or(RootMode::None);
            c.app.set_refuse_name(e.name.clone().into());
            c.app.set_refuse_snapshot_line(
                tr!(
                    "Taken with: {}{}",
                    mode_name(other),
                    e.magisk.as_ref().map(|v| format!(" · Magisk {v}")).unwrap_or_default()
                )
                .into(),
            );
            c.app.set_refuse_device_line(mode_name(mode).into());
            c.app.set_refuse_body(
                tr!(
                    "It was taken with {}. {} is {} now, so restoring it would bring back a root setup Jidr hasn't verified on this device.",
                    mode_name(other),
                    name,
                    mode_name(mode)
                )
                .into(),
            );
            c.app.set_refuse_hint(
                tr!(
                    "Set up {} first, then restore. Snapshots taken while {} restore as usual.",
                    mode_name(other),
                    mode_name(mode)
                )
                .into(),
            );
            c.app.set_refuse_action(tr!("Set up {}…", mode_name(other)).into());
            REFUSED.set(Some((id, other)));
            c.app.set_refuse_open(true);
            return;
        }
        if !running {
            toast(&c.app.as_weak(), tr!("Start {} to restore a snapshot", name));
            return;
        }
        let Some(b) = c.bridge_of(id) else { return };
        let w = c.app.as_weak();
        let label = if e.quick_boot { tr!("Quick boot") } else { e.name.clone() };
        b.run(
            "snapshot.load",
            json!({ "device": id, "name": e.name }),
            |_| {},
            report(&w, &tr!("Restored “{}”", label)),
        );
    });

    let c = ctx.clone();
    ctx.app.on_refuse_act(move || {
        let Some((id, mode)) = REFUSED.take() else {
            return;
        };
        let Some(b) = c.bridge_of(id) else { return };
        let w = c.app.as_weak();
        // root.set is Stream C's command (9c/9d).
        b.run(
            "root.set",
            json!({ "device": id, "mode": mode }),
            |_| {},
            report(&w, tr!("Root set up; the snapshot can be restored now")),
        );
    });

    let c = ctx.clone();
    ctx.app.on_snapshot_save_request(move || {
        let Some((id, name, mode, running, magisk)) = selected(&c) else {
            return;
        };
        if !running {
            toast(&c.app.as_weak(), tr!("Start {} to save a snapshot", name));
            return;
        }
        let sizes: Vec<String> = entries(id)
            .iter()
            .filter(|x| !x.quick_boot && x.size > 0)
            .map(|x| format!("{:.1}", x.size as f64 / 1e9))
            .collect();
        c.app.set_save_name(
            chrono::Local::now()
                .format("Snapshot %b %-d, %H.%M")
                .to_string()
                .into(),
        );
        c.app.set_save_device_name(name.into());
        c.app.set_save_root_kind(root_kind(mode));
        c.app.set_save_root_tag(
            tr!(
                "Taken with: {}{}",
                mode_name(mode),
                magisk
                    .filter(|_| mode == RootMode::Magisk)
                    .map(|v| format!(" · Magisk {v}"))
                    .unwrap_or_default()
            )
            .into(),
        );
        c.app.set_save_hint(match sizes.len() {
            0 => tr!("Snapshots take about as much disk as the device's data.").into(),
            1 => tr!("Its other snapshot is {} GB.", sizes[0]).into(),
            _ => tr!(
                "Its other snapshots are {} and {} GB.",
                sizes[..sizes.len() - 1].join(", "),
                sizes[sizes.len() - 1]
            )
            .into(),
        });
        SAVING.set(Some(id));
        c.app.set_save_open(true);
    });

    let c = ctx.clone();
    ctx.app.on_snapshot_save(move |name| {
        let Some(id) = SAVING.take() else { return };
        let Some(b) = c.bridge_of(id) else { return };
        let w = c.app.as_weak();
        let token = crate::app::defer(move |r: jidr_core::JidrResult<Value>| {
            if let Some(c) = crate::app::ctx() {
                load(&c);
                if let Err(e) = r {
                    toast(&c.app.as_weak(), e.message);
                }
            }
        });
        toast(&w, tr!("Saving “{}”…", name));
        let w2 = w.clone();
        let n = name.to_string();
        b.run(
            "snapshot.save",
            json!({ "device": id, "name": name.as_str() }),
            |_| {},
            move |r| {
                if r.is_ok() {
                    toast(&w2, tr!("Saved snapshot “{}”", n));
                }
                crate::app::fire(token, r);
            },
        );
    });

    let c = ctx.clone();
    ctx.app.on_snapshot_delete(move |i| {
        let Some(e) = entry(&c, i) else { return };
        let Some((id, ..)) = selected(&c) else { return };
        let c2 = c.clone();
        crate::launcher::confirm(
            &c,
            &tr!("Delete “{}”?", e.name),
            &tr!(
                "Frees {}. The device itself doesn't change. This can't be undone.",
                if e.size > 0 {
                    model::gb(e.size)
                } else {
                    tr!("its disk space")
                }
            ),
            &tr!("Delete"),
            move || {
                let Some(b) = c2.bridge_of(id) else { return };
                let token = crate::app::defer(move |r: jidr_core::JidrResult<Value>| {
                    if let Some(c) = crate::app::ctx() {
                        load(&c);
                        match r {
                            Ok(_) => toast(&c.app.as_weak(), tr!("Deleted the snapshot")),
                            Err(e) => toast(&c.app.as_weak(), e.message),
                        }
                    }
                });
                b.call(
                    "snapshot.delete",
                    json!({ "device": id, "name": e.name }),
                    move |r| crate::app::fire(token, r),
                );
            },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    /// Regression: opening device B without selecting it first kept A's
    /// cards, and Delete or Restore sent A's snapshot name with B's id.
    #[test]
    fn another_devices_cards_are_never_shown_or_used() {
        crate::offscreen::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let app = crate::AppWindow::new().unwrap();
        let ctx = crate::app::tests::test_ctx(&app, tmp.path());
        wire(&ctx);
        let devices = crate::fixtures::device_infos();
        let (a, b) = (devices[0].device.id, devices[1].device.id);
        ctx.state.borrow_mut().data.insert(
            HostKey::Local,
            crate::bridge::Data {
                devices,
                ..Default::default()
            },
        );
        let load_as = |id| {
            let loaded = parse(&list());
            app.set_snapshots(ModelRc::new(VecModel::from(
                loaded
                    .iter()
                    .map(|e| vm(e, &crate::fixtures::clock()))
                    .collect::<Vec<_>>(),
            )));
            ENTRIES.with(|e| *e.borrow_mut() = (Some(id), loaded));
        };

        // A's cards, with B selected: the actions do nothing.
        load_as(a);
        ctx.state.borrow_mut().selected = Some((HostKey::Local, b));
        app.invoke_snapshot_delete(1);
        app.invoke_restore_snapshot(0, 1);
        assert!(!app.get_confirm_open(), "no Delete of A's snapshot on B");
        assert!(!app.get_refuse_open());

        // Opening B's tab drops A's cards.
        ctx.state.borrow_mut().selected = Some((HostKey::Local, a));
        crate::launcher::open_tab(&ctx, (HostKey::Local, b));
        assert_eq!(app.get_snapshots().row_count(), 0);

        // A's own cards still work.
        load_as(a);
        ctx.state.borrow_mut().selected = Some((HostKey::Local, a));
        app.invoke_snapshot_delete(1);
        assert!(app.get_confirm_open());
    }

    /// Regression: with either dialog open for A, a click on B's tab made
    /// its button act on B, whose root mode could change.
    #[test]
    fn an_open_dialog_keeps_its_device_when_another_tab_is_opened() {
        crate::offscreen::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let app = crate::AppWindow::new().unwrap();
        let ctx = crate::app::tests::test_ctx(&app, tmp.path());
        wire(&ctx);
        let mut devices = crate::fixtures::device_infos();
        for d in &mut devices {
            d.device.status = jidr_core::DeviceStatus::Running;
        }
        let (a, b) = (devices[0].device.id, devices[1].device.id);
        let name = devices[0].device.name.clone();
        ctx.state.borrow_mut().data.insert(
            HostKey::Local,
            crate::bridge::Data {
                devices,
                ..Default::default()
            },
        );
        crate::launcher::open_tab(&ctx, (HostKey::Local, a));
        let loaded = parse(&list());
        let refused = loaded.iter().position(|e| !e.restorable).unwrap();
        let mode = loaded[refused].root_mode.unwrap();
        ENTRIES.with(|e| *e.borrow_mut() = (Some(a), loaded));

        app.invoke_restore_snapshot(0, refused as i32);
        assert!(app.get_refuse_open());
        app.invoke_snapshot_save_request();
        assert!(app.get_save_open());
        crate::launcher::open_tab(&ctx, (HostKey::Local, b));
        assert_eq!(app.get_save_device_name(), name.as_str());
        assert_eq!(REFUSED.get(), Some((a, mode)));
        assert_eq!(SAVING.get(), Some(a));
        // The buttons take what was noted, and act once.
        app.invoke_refuse_act();
        app.invoke_snapshot_save("Now".into());
        assert_eq!((REFUSED.get(), SAVING.get()), (None, None));
    }

    fn list() -> Value {
        json!({ "device_root_mode": "none", "snapshots": [
            { "name": "default_boot", "quick_boot": true, "root_mode": null, "size_bytes": 0, "restorable": true },
            { "name": "Clean install", "root_mode": "magisk", "magisk_version": "30.7",
              "created_at": "2026-10-09T18:40:00Z", "size_bytes": 2100000000u64, "restorable": false },
            { "name": "Logged in", "root_mode": "none", "created_at": "2026-10-13T11:02:00Z",
              "size_bytes": 2400000000u64, "restorable": true }
        ]})
    }

    /// Regression: switching tabs left the previous one selected, so "Save
    /// snapshot…" in the tab saved the other device.
    #[test]
    fn switching_tabs_selects_the_tabs_device() {
        crate::offscreen::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let app = crate::AppWindow::new().unwrap();
        let ctx = crate::app::tests::test_ctx(&app, tmp.path());
        crate::launcher::wire(&ctx);
        let devices = crate::fixtures::device_infos();
        let keys = [
            (HostKey::Local, devices[0].device.id),
            (HostKey::Local, devices[1].device.id),
        ];
        ctx.state.borrow_mut().data.insert(
            HostKey::Local,
            crate::bridge::Data {
                devices,
                ..Default::default()
            },
        );
        for key in &keys {
            crate::launcher::open_tab(&ctx, key.clone());
        }
        app.invoke_select_tab(0);
        assert_eq!(ctx.state.borrow().selected.as_ref(), Some(&keys[0]));
        app.invoke_shortcut("tab-2".into());
        assert_eq!(ctx.state.borrow().selected.as_ref(), Some(&keys[1]));
    }

    #[test]
    fn list_parses_and_sorts_quick_boot_last() {
        let e = sorted(parse(&list()));
        assert_eq!(
            e.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
            ["Clean install", "Logged in", "default_boot"]
        );
        let clock = crate::fixtures::clock();
        let v = vm(&e[0], &clock);
        assert_eq!(v.tag, "Taken with: Full root");
        assert!(v.refused);
        assert_eq!(v.size, "2.1 GB");
        assert_eq!(vm(&e[2], &clock).name, "Quick boot");
    }

    #[test]
    fn banner_explains_refusals() {
        let e = parse(&list());
        let (text, warn) = banner("Pixel-ish 6.1", RootMode::None, &e);
        assert!(warn);
        assert!(
            text.contains("Not rooted now") && text.contains("Full root"),
            "{text}"
        );
        let ok: Vec<Entry> = e
            .into_iter()
            .map(|mut x| {
                x.restorable = true;
                x
            })
            .collect();
        let (text, warn) = banner("Pixel-ish 6.1", RootMode::Magisk, &ok);
        assert!(!warn);
        assert!(
            text.contains("all 2 can be restored") && text.contains("4.5 GB"),
            "{text}"
        );
    }
}
