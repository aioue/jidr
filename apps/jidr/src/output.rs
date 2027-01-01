//! Printing results: human text, or a versioned JSON envelope (D10).

use std::io::{IsTerminal, Write};

use jidr_core::{JidrError, Job, display_path};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

/// Version of the `--json` envelope. Bump on breaking changes (docs/cli.md).
pub const JSON_VERSION: u32 = 1;

/// A write to stdout failed for another reason than a closed pipe.
static WRITE_FAILED: AtomicBool = AtomicBool::new(false);

/// Writes to stdout; everything the CLI prints there goes through this or
/// [`line`], because `println!` panics when stdout is closed (`jidr … | head`).
/// `false` once it can't be written, so a loop can end. A closed pipe says
/// nothing; any other failure is reported and makes [`write_failed`] true.
pub fn write(bytes: &[u8]) -> bool {
    let mut stdout = std::io::stdout().lock();
    match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        Ok(()) => true,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::BrokenPipe
                && !WRITE_FAILED.swap(true, Ordering::Relaxed)
            {
                let _ = writeln!(std::io::stderr(), "error: can't write to stdout: {e}");
            }
            false
        }
    }
}

/// [`write`] with a newline.
pub fn line(text: impl std::fmt::Display) -> bool {
    write(format!("{text}\n").as_bytes())
}

/// Writes to stderr, for messages: `eprint!` panics when nobody reads stderr
/// any more (`jidr … 2>&1 | head`).
pub fn note_raw(text: impl std::fmt::Display) {
    let mut stderr = std::io::stderr().lock();
    let _ = write!(stderr, "{text}").and_then(|()| stderr.flush());
}

/// [`note_raw`] with a newline.
pub fn note(text: impl std::fmt::Display) {
    note_raw(format_args!("{text}\n"));
}

/// Whether output was lost (not to a closed pipe): the exit code can't be 0.
pub fn write_failed() -> bool {
    WRITE_FAILED.load(Ordering::Relaxed)
}

/// The shell completion script. Built in memory first: `clap_complete` panics
/// when its writer fails.
pub fn completions(shell: clap_complete::Shell) {
    use clap::CommandFactory;
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut crate::cli::Cli::command(), "jidr", &mut script);
    write(&script);
}

#[derive(Debug, Clone, Copy)]
pub struct Out {
    pub json: bool,
    pub quiet: bool,
    /// `--fields`: what a JSON result keeps (empty: all of it).
    pub fields: &'static [String],
}

/// The last progress message written where nobody rewrites lines: a job
/// reports many percentages for one message, and a script or an agent that
/// reads stderr needs it once.
static LAST_PROGRESS: Mutex<String> = Mutex::new(String::new());

impl Out {
    /// What `cli` asks for. The field names are leaked so that `Out` stays
    /// `Copy`: one command line has few.
    pub fn of(cli: &crate::cli::Cli) -> Self {
        Self {
            json: cli.json || !cli.fields.is_empty(),
            quiet: cli.quiet,
            fields: if cli.fields.is_empty() {
                &[]
            } else {
                cli.fields.clone().leak()
            },
        }
    }

    /// Prints a successful result.
    pub fn ok(&self, result: &Value, human: impl FnOnce(&Value) -> String) {
        let text = self.result(result, human);
        if !text.is_empty() {
            line(text.trim_end());
        }
    }

    /// What [`ok`](Self::ok) prints.
    fn result(&self, result: &Value, human: impl FnOnce(&Value) -> String) -> String {
        if self.json {
            let only;
            let result = if self.fields.is_empty() {
                result
            } else {
                only = jidr_client::pick::fields(result, self.fields);
                &only
            };
            json!({ "jidr_json": JSON_VERSION, "ok": true, "result": result }).to_string()
        } else {
            human(result)
        }
    }

    /// Prints an error (to stdout as JSON, else stderr) and returns its exit code.
    pub fn err(&self, e: &JidrError) -> u8 {
        if self.json {
            // A failed shell command's result goes beside the error.
            let mut data = e.data.clone();
            let result = data
                .as_mut()
                .and_then(|d| d.as_object_mut()?.remove("result"));
            let mut doc = json!({ "jidr_json": JSON_VERSION, "ok": false, "error": { "code": e.code, "exit_code": e.code.exit_code(), "message": e.message, "data": data } });
            if let Some(r) = result {
                doc["result"] = r;
            }
            line(doc);
        } else {
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "error: {}", e.message);
            if let Some(hint) = hint(e) {
                let _ = writeln!(stderr, "hint: {hint}");
            }
        }
        e.code.exit_code()
    }

    /// Progress of a job, on stderr.
    pub fn progress(&self, job: &Job) {
        let pct = job
            .progress
            .map(|p| format!("{:>3.0}%", p * 100.0))
            .unwrap_or_else(|| "  …".into());
        let message = format!("{} {}", job.kind, job.message);
        if !std::io::stderr().is_terminal() {
            let mut last = LAST_PROGRESS.lock().unwrap_or_else(PoisonError::into_inner);
            if *last == message {
                return;
            }
            last.clone_from(&message);
        }
        self.progress_text(&format!("[{pct}] {message}"));
    }

    /// Ends a progress line.
    pub fn progress_done(&self) {
        if !self.json && !self.quiet && std::io::stderr().is_terminal() {
            note("");
        }
    }

    /// A progress line without a job (`\r`-rewritten on a terminal).
    pub fn progress_text(&self, text: &str) {
        if self.json || self.quiet {
            return;
        }
        let mut stderr = std::io::stderr().lock();
        if std::io::stderr().is_terminal() {
            let _ = write!(stderr, "\r\x1b[2K{text}");
        } else {
            let _ = writeln!(stderr, "{text}");
        }
        let _ = stderr.flush();
    }

    /// Informational line on stderr.
    pub fn info(&self, text: &str) {
        if !self.json && !self.quiet {
            note(text);
        }
    }
}

fn hint(e: &JidrError) -> Option<&'static str> {
    use jidr_core::ErrorCode::*;
    match e.code {
        // A remote mismatch says which side to upgrade; restarting this machine's daemon won't help.
        DaemonStale if e.data.as_ref().is_some_and(|d| d["remote"] == true) => None,
        DaemonStale => Some("run again with --restart-stale to replace the running daemon"),
        Busy => Some("wait for the running operation, or cancel it with `jidr jobs cancel <job>`"),
        BootTimeout => Some(
            "try `jidr device start <name> --cold-boot`, or get the emulator log with `jidr device logs <name>`",
        ),
        ResourceExhausted => Some(
            "see `jidr budget`; stop or hibernate a device (`jidr device hibernate <name>`), or start with `--force`",
        ),
        _ => None,
    }
}

/// An image as a `--image` selector: `35:google_apis`, `37.0:google_apis`,
/// from a serialized `ImageRef` (#123: with its minor version and suffix).
pub fn image_selector(i: &Value) -> String {
    let minor = i["minor"]
        .as_u64()
        .map(|m| format!(".{m}"))
        .unwrap_or_default();
    let suffix = i["suffix"]
        .as_str()
        .map(|x| format!("-{x}"))
        .unwrap_or_default();
    format!("{}{minor}{suffix}:{}", i["api"], s(i, "tag"))
}

fn s(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// A path field, as people read it ([`display_path`]).
fn path(v: &Value, key: &str) -> String {
    display_path(s(v, key))
}

/// Left-aligned columns.
pub fn table(headers: &[&str], rows: Vec<Vec<String>>) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for r in &rows {
        for (i, c) in r.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(c.chars().count());
            }
        }
    }
    let line = |cells: Vec<String>| {
        cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c:<w$}", w = widths.get(i).copied().unwrap_or(0)))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_string()
    };
    let mut out = vec![line(headers.iter().map(|h| h.to_string()).collect())];
    out.extend(rows.into_iter().map(line));
    out.join("\n")
}

pub fn device_status(d: &Value) -> String {
    let state = d["status"]["state"].as_str().unwrap_or("?").to_string();
    match d["status"]["reason"].as_str() {
        Some(r) => format!("{state} ({r})"),
        None => state,
    }
}

pub fn devices(v: &Value) -> String {
    let rows: Vec<Vec<String>> = v
        .as_array()
        .map(|a| a.iter().map(device_row).collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return "No devices. Create one with `jidr device create <name> --image 35`.".into();
    }
    table(&["NAME", "STATUS", "IMAGE", "ROOT", "SERIAL"], rows)
}

fn device_row(d: &Value) -> Vec<String> {
    vec![
        s(d, "name"),
        device_status(d),
        image_selector(&d["image"]),
        s(&d["root"], "mode"),
        s(&d["runtime"], "adb_serial"),
    ]
}

/// `device list --all-hosts`: `{devices, unreachable}` with a HOST column
/// (`local` for this machine), then one line for each host that didn't answer.
pub fn all_hosts_devices(v: &Value) -> String {
    let rows: Vec<Vec<String>> = v["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let host = d["host"].as_str().unwrap_or("local").to_owned();
            let mut row = device_row(d);
            row.insert(0, host);
            row
        })
        .collect();
    let mut lines = vec![if rows.is_empty() {
        "No devices. Create one with `jidr device create <name> --image 35`.".to_owned()
    } else {
        table(&["HOST", "NAME", "STATUS", "IMAGE", "ROOT", "SERIAL"], rows)
    }];
    for u in v["unreachable"].as_array().into_iter().flatten() {
        let message = u["error"]["message"].as_str().unwrap_or("no answer");
        lines.push(format!(
            "{}: unreachable ({})",
            s(u, "host"),
            message.lines().next().unwrap_or_default()
        ));
    }
    lines.join("\n")
}

/// `physical.list`.
pub fn phones(v: &Value) -> String {
    let rows: Vec<Vec<String>> = v
        .as_array()
        .map(|a| a.iter().map(phone_row).collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return "No phones. Plug one in over USB with USB debugging on (Settings › Developer options).".into();
    }
    let mut text = table(&["SERIAL", "STATE", "MODEL", "ANDROID", "BATTERY"], rows);
    for p in v.as_array().into_iter().flatten() {
        if let Some(h) = p["hint"].as_str() {
            text.push_str(&format!("\n{}: {h}", s(p, "serial")));
        }
    }
    text
}

fn phone_row(p: &Value) -> Vec<String> {
    let model = match (p["manufacturer"].as_str(), p["model"].as_str()) {
        (Some(m), Some(n)) if !n.starts_with(m) => format!("{m} {n}"),
        (_, Some(n)) => n.to_string(),
        _ => String::new(),
    };
    let android = match (p["android"].as_str(), p["api"].as_u64()) {
        (Some(a), Some(api)) => format!("{a} (API {api})"),
        _ => String::new(),
    };
    let battery = match p["battery"]["level"].as_u64() {
        Some(l) if p["battery"]["charging"] == true => format!("{l}% charging"),
        Some(l) => format!("{l}%"),
        None => String::new(),
    };
    vec![s(p, "serial"), s(p, "state"), model, android, battery]
}

/// `physical.details`.
pub fn phone(p: &Value) -> String {
    let row = phone_row(p);
    let mut lines = vec![
        format!("Serial:   {}", row[0]),
        format!("State:    {}", row[1]),
    ];
    let mut add = |k: &str, v: String| {
        if !v.is_empty() {
            lines.push(format!("{k:<9} {v}"));
        }
    };
    add("Model:", row[2].clone());
    add("Android:", row[3].clone());
    add("Battery:", row[4].clone());
    if let (Some(w), Some(h)) = (
        p["screen"]["width"].as_u64(),
        p["screen"]["height"].as_u64(),
    ) {
        let dpi = p["screen"]["density"]
            .as_u64()
            .map(|d| format!(" · {d} dpi"))
            .unwrap_or_default();
        add("Screen:", format!("{w}×{h}{dpi}"));
    }
    add("ABI:", s(p, "abi"));
    add(
        "Via:",
        match (s(p, "connection").as_str(), p["usb"].as_str()) {
            ("usb", Some(port)) => format!("USB {port}"),
            ("usb", None) => "USB".into(),
            _ => "Wi-Fi".into(),
        },
    );
    if let Some(h) = p["hint"].as_str() {
        lines.push(String::new());
        lines.push(h.to_string());
    }
    lines.join("\n")
}

/// `host.budget`.
pub fn budget(v: &Value) -> String {
    let gb = |key: &Value| key.as_f64().unwrap_or(0.0) / 1024.0;
    let mut text = format!(
        "RAM budget: {:.1} of {:.1} GB used ({}% of {:.1} GB host RAM, {:.1} GB available now)",
        gb(&v["used_mb"]),
        gb(&v["budget_mb"]),
        v["budget_percent"],
        gb(&v["total_mb"]),
        gb(&v["available_mb"]),
    );
    let rows: Vec<Vec<String>> = v["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            vec![
                s(d, "name"),
                format!("{:.1} GB", gb(&d["expected_mb"])),
                if d["measured_mb"].is_null() {
                    "-".into()
                } else {
                    format!("{:.1} GB", gb(&d["measured_mb"]))
                },
            ]
        })
        .collect();
    if !rows.is_empty() {
        text.push('\n');
        text.push_str(&table(&["DEVICE", "EXPECTED", "MEASURED"], rows));
    }
    text
}

pub fn device(d: &Value) -> String {
    format!(
        "{}  {}  {}  root {}{}",
        s(d, "name"),
        device_status(d),
        image_selector(&d["image"]),
        s(&d["root"], "mode"),
        d["runtime"]["adb_serial"]
            .as_str()
            .map(|x| format!("  {x}"))
            .unwrap_or_default()
    )
}

/// A `device.stop` result.
pub fn stopped(d: &Value) -> String {
    let mut line = device(d);
    if d["state_saved"] == false {
        line.push_str(&format!(
            "\nWarning: {}'s state was not saved: the emulator was stopped before it finished saving. The next start is a cold boot.",
            s(d, "name")
        ));
    }
    line
}

pub fn images(v: &Value) -> String {
    let rows: Vec<Vec<String>> = v
        .as_array()
        .map(|a| {
            a.iter()
                .map(|i| {
                    let size = i["size"].as_u64().unwrap_or(0);
                    vec![
                        image_selector(i),
                        s(i, "abi"),
                        s(i, "revision"),
                        if size > 0 {
                            format!("{:.0} MB", size as f64 / 1e6)
                        } else {
                            String::new()
                        },
                        s(i, "support"),
                        if i["installed_in"].is_string() {
                            "installed".into()
                        } else {
                            String::new()
                        },
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    table(&["IMAGE", "ABI", "REVISION", "SIZE", "SUPPORT", ""], rows)
}

pub fn profiles(v: &Value) -> String {
    let rows = v
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| {
                    vec![
                        s(p, "id"),
                        s(p, "name"),
                        format!("{}×{} @{}dpi", p["width"], p["height"], p["density"]),
                        format!("{} MB", p["ram_mb"]),
                        s(p, "cpus"),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    table(&["ID", "NAME", "SCREEN", "RAM", "CPUS"], rows)
}

pub fn jobs(v: &Value) -> String {
    let rows = v
        .as_array()
        .map(|a| {
            a.iter()
                .map(|j| {
                    vec![
                        s(j, "id"),
                        s(j, "kind"),
                        s(j, "state"),
                        j["progress"]
                            .as_f64()
                            .map(|p| format!("{:.0}%", p * 100.0))
                            .unwrap_or_default(),
                        s(j, "message"),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    table(&["JOB", "KIND", "STATE", "PROGRESS", "MESSAGE"], rows)
}

/// `ui.dump` / `physical.ui_dump`: the outline, or with `full` the XML.
pub fn ui_tree(v: &Value, full: bool) -> String {
    let xml = v["xml"].as_str().unwrap_or_default();
    if full {
        return xml.to_owned();
    }
    jidr_client::outline::android(xml, 1.0).unwrap_or_else(|| xml.to_owned())
}

/// Any `root.cacert.*` result: install, list/verify or remove.
pub fn certs(v: &Value) -> String {
    let s = |v: &Value| v.as_str().unwrap_or("?").to_string();
    if let Some(c) = v.get("cert") {
        return if v["changed"] == false {
            format!(
                "{} ({}) is already a trusted system certificate.",
                s(&c["subject"]),
                s(&c["file"])
            )
        } else {
            format!(
                "{} ({}) is now a trusted system certificate.",
                s(&c["subject"]),
                s(&c["file"])
            )
        };
    }
    if let Some(removed) = v.get("removed").and_then(Value::as_array) {
        let files: Vec<String> = removed.iter().map(|c| s(&c["file"])).collect();
        return if files.is_empty() {
            "No Jidr CA certificate to remove.".into()
        } else {
            format!("Removed {}.", files.join(", "))
        };
    }
    let certs = v["certs"].as_array().cloned().unwrap_or_default();
    if certs.is_empty() {
        return format!(
            "No CA certificates added (system store: {}).",
            s(&v["store"])
        );
    }
    let rows = certs
        .iter()
        .map(|c| {
            vec![
                s(&c["file"]),
                s(&c["subject"]),
                if c["trusted"] == true {
                    "yes".into()
                } else {
                    "after restart".into()
                },
            ]
        })
        .collect();
    format!(
        "{}\nSystem store: {}",
        table(&["FILE", "SUBJECT", "TRUSTED"], rows),
        s(&v["store"])
    )
}

/// An `input.screen` or `physical.screen` result.
pub fn screen_size(v: &Value) -> String {
    format!("{}×{}", v["width"], v["height"])
}

/// An `input.gamepad.list` result.
pub fn gamepads(v: &Value) -> String {
    let all = v["controllers"].as_array().cloned().unwrap_or_default();
    if all.is_empty() {
        return "No game controller is connected to this computer.".into();
    }
    all.iter()
        .map(|c| {
            let ids = match (c["vendor"].as_u64(), c["product"].as_u64()) {
                (Some(v), Some(p)) => format!("  {v:04x}:{p:04x}"),
                _ => String::new(),
            };
            format!(
                "{}  {}{ids}",
                c["id"].as_u64().unwrap_or(0),
                c["name"].as_str().unwrap_or("?")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// An `input.gamepad.connect` result.
pub fn gamepad(v: &Value) -> String {
    let name = v["controller"]["name"].as_str().unwrap_or("The controller");
    let why = match v["ended"].as_str() {
        Some("unplugged") => "it was disconnected from this computer",
        Some("device_stopped") => "the device stopped",
        _ => "you disconnected it",
    };
    format!(
        "{name} stopped driving the device: {why} ({} reports sent).",
        v["reports"].as_u64().unwrap_or(0)
    )
}

/// An `audio.inject` result.
pub fn audio(v: &Value) -> String {
    let secs = |k: &str| v[k].as_f64().unwrap_or(0.0);
    let how = if v["stopped"] == true {
        "Stopped after"
    } else {
        "Played"
    };
    let loops = v["loops"].as_u64().unwrap_or(0);
    let passes = if loops > 1 {
        format!(", {loops} passes")
    } else {
        String::new()
    };
    let converted = match v["converted_from"].as_str() {
        Some(f) => format!(", converted from {f}"),
        None => String::new(),
    };
    format!(
        "{how} {:.1} s of {:.1} s into the microphone ({} Hz, {} ch, {}{converted}{passes}).",
        secs("played_s"),
        secs("duration_s"),
        v["sample_rate"].as_u64().unwrap_or(0),
        v["channels"].as_u64().unwrap_or(0),
        v["format"].as_str().unwrap_or("?"),
    )
}

/// A `gps.route` result: how far the replay got.
pub fn route(v: &Value) -> String {
    let km = |k: &str| v[k].as_f64().unwrap_or(0.0) / 1000.0;
    let (done, total) = (km("distance_m"), km("total_m"));
    let laps = match v["laps"].as_u64().unwrap_or(0) {
        0 => String::new(),
        1 => " after 1 full lap".into(),
        n => format!(" after {n} full laps"),
    };
    if done >= total {
        format!("The route ended: {total:.1} km{laps}.")
    } else {
        format!("The route stopped at {done:.1} of {total:.1} km{laps}.")
    }
}

/// A `gps.route_control` result.
pub fn route_control(v: &Value, device: &str) -> String {
    // The daemon keeps an f32: 1.1 comes back as 1.100000023841858.
    let speed = v["speed"].as_f64().unwrap_or(1.0) as f32;
    if v["paused"] == true {
        format!("The route on {device} is paused, at {speed}×.")
    } else {
        format!("The route on {device} is playing at {speed}×.")
    }
}

/// A `file.sync.start` result.
pub fn sync(v: &Value) -> String {
    let id = s(v, "id");
    let dest = format!("{}:{}", s(v, "name"), s(v, "remote"));
    let error = match v["last_error"].as_str() {
        Some(e) => format!("\nLast error: {e}"),
        None => String::new(),
    };
    match v["state"].as_str() {
        Some("mirroring") => format!(
            "Syncing {} to {dest} ({} files); the first copy is running. Stop it with `jidr sync stop {}`.{error}",
            path(v, "local"),
            s(v, "files"),
            short_id(&id)
        ),
        _ => format!(
            "Syncing {} to {dest}: {} files copied. Stop it with `jidr sync stop {}`.{error}",
            path(v, "local"),
            s(v, "pushed"),
            short_id(&id)
        ),
    }
}

/// A `file.sync.stop` result.
pub fn sync_stopped(v: &Value) -> String {
    format!(
        "Stopped syncing {} to {}:{}.",
        path(v, "local"),
        s(v, "name"),
        s(v, "remote")
    )
}

/// `file.sync.list`.
pub fn syncs(v: &Value) -> String {
    let rows: Vec<Vec<String>> = v
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|x| {
            vec![
                short_id(&s(x, "id")).to_string(),
                s(x, "name"),
                path(x, "local"),
                s(x, "remote"),
                s(x, "state"),
                s(x, "pushed"),
                s(x, "removed"),
                s(x, "last_error"),
            ]
        })
        .collect();
    if rows.is_empty() {
        return "No folders are syncing.".into();
    }
    table(
        &[
            "ID", "DEVICE", "LOCAL", "REMOTE", "STATE", "PUSHED", "REMOVED", "ERROR",
        ],
        rows,
    )
}

/// One batch of a remote sync (`jidr sync start` on a host): what went to
/// the host's staging folder.
pub fn sync_batch(put: u64, deleted: u64, bytes: u64, sent: u64) -> String {
    let mut parts = Vec::new();
    if put > 0 {
        parts.push(format!(
            "sent {put} {} ({}, {} over the connection)",
            if put == 1 { "file" } else { "files" },
            size(bytes),
            size(sent)
        ));
    }
    if deleted > 0 {
        parts.push(format!(
            "deleted {deleted} {}",
            if deleted == 1 { "path" } else { "paths" }
        ));
    }
    if parts.is_empty() {
        return "Synced: nothing changed.".into();
    }
    format!("Synced: {}.", parts.join(", "))
}

/// A byte count for people: `512 B`, `1.5 kB`, `2.4 MB`, `1.1 GB`.
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if bytes < 1000 {
        format!("{bytes} B")
    } else if b < 1e6 {
        format!("{:.1} kB", b / 1e3)
    } else if b < 1e9 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.1} GB", b / 1e9)
    }
}

/// The first 8 characters of an id (enough for `jidr sync stop`).
fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// A `network.shaping.*` result: one line when every interface agrees, a
/// table when they don't.
pub fn shaping(v: &Value) -> String {
    let ifaces = v["interfaces"].as_array().cloned().unwrap_or_default();
    let names: Vec<&str> = ifaces.iter().filter_map(|i| i["name"].as_str()).collect();
    let dns = |v: &Value| match v["dns"].as_str() {
        Some("slow") => format!(
            "DNS queries delayed {} ms",
            v["dns_delay_ms"].as_u64().unwrap_or(0)
        ),
        Some("fail") => "DNS failing (no answers)".to_string(),
        _ => String::new(),
    };
    if ifaces.is_empty() {
        return "No packet loss or bad DNS.".to_string();
    }
    match (v["loss_pct"].as_f64(), v["dns"].as_str()) {
        (Some(p), Some(_)) => {
            let loss = if p == 0.0 {
                "No packet loss".to_string()
            } else {
                format!("{p}% of outgoing packets dropped")
            };
            let dns = dns(v);
            let sep = if dns.is_empty() { "" } else { ", " };
            format!("{loss}{sep}{dns} ({}).", names.join(", "))
        }
        _ => table(
            &["INTERFACE", "LOSS", "DNS", "QDISC"],
            ifaces
                .iter()
                .map(|i| {
                    let d = dns(i);
                    vec![
                        i["name"].as_str().unwrap_or("?").to_string(),
                        format!("{}%", i["loss_pct"].as_f64().unwrap_or(0.0)),
                        if d.is_empty() { "normal".into() } else { d },
                        i["qdisc"].as_str().unwrap_or("").to_string(),
                    ]
                })
                .collect(),
        ),
    }
}

/// An `identity.*` result.
pub fn identity(v: &Value) -> String {
    format!(
        "Android ID: {}\nIMEI:       {}",
        v["android_id"].as_str().unwrap_or("none"),
        v["imei"].as_str().unwrap_or("none")
    )
}

/// Pretty JSON for results without a dedicated view.
pub fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// `media.record`'s result.
pub fn recording(v: &Value) -> String {
    let audio = if v["audio"] == true { "" } else { ", no audio" };
    format!(
        "Saved {} ({:.0} s{audio}).",
        v["path"].as_str().unwrap_or("?"),
        v["duration_s"].as_f64().unwrap_or(0.0)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_timeout_points_at_the_command_that_has_the_emulator_log() {
        let e = JidrError::new(jidr_core::ErrorCode::BootTimeout, "timed out");
        let h = hint(&e).unwrap();
        assert!(h.contains("`jidr device logs <name>`"), "{h}");
    }

    #[test]
    fn recording_says_when_audio_is_missing() {
        let v = json!({ "path": "/m/a.mp4", "duration_s": 4.9, "audio": true });
        assert_eq!(recording(&v), "Saved /m/a.mp4 (5 s).");
        let v = json!({ "path": "/m/a.mp4", "duration_s": 4.9, "audio": false });
        assert_eq!(recording(&v), "Saved /m/a.mp4 (5 s, no audio).");
    }

    #[test]
    fn routes_say_how_far_they_got() {
        let v = json!({ "distance_m": 10_800.0, "total_m": 10_800.0, "laps": 0 });
        assert_eq!(route(&v), "The route ended: 10.8 km.");
        let v = json!({ "distance_m": 4_100.0, "total_m": 10_800.0, "laps": 2 });
        assert_eq!(
            route(&v),
            "The route stopped at 4.1 of 10.8 km after 2 full laps."
        );
        let v = json!({ "speed": 1.1f32, "paused": false });
        assert_eq!(
            route_control(&v, "Phone"),
            "The route on Phone is playing at 1.1×."
        );
        let v = json!({ "speed": 2.0, "paused": true });
        assert_eq!(
            route_control(&v, "Phone"),
            "The route on Phone is paused, at 2×."
        );
    }

    #[test]
    fn remote_sync_batches_and_sizes() {
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_500), "1.5 kB");
        assert_eq!(size(2_400_000), "2.4 MB");
        assert_eq!(
            sync_batch(1, 0, 1_500, 0),
            "Synced: sent 1 file (1.5 kB, 0 B over the connection)."
        );
        assert_eq!(
            sync_batch(3, 2, 3_000, 2_000),
            "Synced: sent 3 files (3.0 kB, 2.0 kB over the connection), deleted 2 paths."
        );
        assert_eq!(sync_batch(0, 1, 0, 0), "Synced: deleted 1 path.");
        assert_eq!(sync_batch(0, 0, 0, 0), "Synced: nothing changed.");
    }

    /// Regression (#175): a Windows daemon's canonical folder showed as
    /// `\\?\C:\…`. `--json` prints it as the daemon sent it.
    #[test]
    fn synced_folders_show_ordinary_windows_paths() {
        type Text = fn(&Value) -> String;
        let human = Out {
            json: false,
            quiet: false,
            fields: &[],
        };
        let as_json = Out {
            json: true,
            quiet: false,
            fields: &[],
        };
        for (local, shown) in [
            (r"\\?\C:\me\site", r"C:\me\site"),
            (r"\\?\UNC\nas\web\site", r"\\nas\web\site"),
            (r"\\?\Volume{b75e2c83}\site", r"\\?\Volume{b75e2c83}\site"),
        ] {
            let sync = |state: &str| {
                json!({ "id": "4b0c1a2e-0000", "name": "Pixel", "local": local,
                    "remote": "/sdcard/x", "state": state, "files": 3, "pushed": 3, "removed": 0 })
            };
            let (first, watching) = (sync("mirroring"), sync("watching"));
            let list = json!([watching]);
            let texts: [(&Value, Text, String); 4] = [
                (&first, super::sync, format!("Syncing {shown} to Pixel")),
                (&watching, super::sync, format!("Syncing {shown} to Pixel")),
                (&list, syncs, format!("Pixel   {shown}  /sdcard/x")),
                (
                    &watching,
                    sync_stopped,
                    format!("Stopped syncing {shown} to Pixel:/sdcard/x."),
                ),
            ];
            for (v, text, want) in texts {
                let got = human.result(v, text);
                assert!(got.contains(&want), "{got}");
                let line: Value = serde_json::from_str(&as_json.result(v, text)).unwrap();
                assert_eq!(
                    line,
                    json!({ "jidr_json": JSON_VERSION, "ok": true, "result": v })
                );
            }
        }
    }

    #[test]
    fn tables_align() {
        let t = table(
            &["A", "LONGER"],
            vec![vec!["xyz".into(), "1".into()], vec!["q".into(), "".into()]],
        );
        assert_eq!(t, "A    LONGER\nxyz  1\nq");
    }

    #[test]
    fn cert_results() {
        let c = json!({ "file": "a4ac454c.0", "subject": "Jidr Test CA", "trusted": true });
        assert!(certs(&json!({ "cert": c, "changed": true })).contains("is now a trusted"));
        assert!(certs(&json!({ "cert": c, "changed": false })).contains("already"));
        assert_eq!(certs(&json!({ "removed": [c] })), "Removed a4ac454c.0.");
        let t = certs(&json!({ "store": "/apex/x", "certs": [c] }));
        assert!(t.contains("Jidr Test CA") && t.contains("yes") && t.ends_with("/apex/x"));
        assert!(certs(&json!({ "store": "/apex/x", "certs": [] })).starts_with("No CA"));
    }

    #[test]
    fn shaping_results() {
        let i = |name: &str, loss: f64| json!({ "name": name, "loss_pct": loss, "qdisc": "netem", "dns": "normal" });
        let v = json!({ "loss_pct": 10.0, "dns": "normal",
            "interfaces": [i("radio0", 10.0), i("wlan0", 10.0)] });
        assert_eq!(
            shaping(&v),
            "10% of outgoing packets dropped (radio0, wlan0)."
        );
        let v = json!({ "loss_pct": 0.0, "dns": "normal", "interfaces": [i("wlan0", 0.0)] });
        assert_eq!(shaping(&v), "No packet loss (wlan0).");
        let v = json!({ "loss_pct": 0.0, "dns": "slow", "dns_delay_ms": 3000,
            "interfaces": [i("wlan0", 0.0)] });
        assert_eq!(
            shaping(&v),
            "No packet loss, DNS queries delayed 3000 ms (wlan0)."
        );
        let v = json!({ "loss_pct": 5.0, "dns": "fail", "interfaces": [i("wlan0", 5.0)] });
        assert_eq!(
            shaping(&v),
            "5% of outgoing packets dropped, DNS failing (no answers) (wlan0)."
        );
        let v = json!({ "loss_pct": null, "dns": "normal",
            "interfaces": [i("radio0", 0.0), i("wlan0", 2.5)] });
        assert!(
            shaping(&v).contains("wlan0      2.5%  normal"),
            "{}",
            shaping(&v)
        );
        let v = json!({ "loss_pct": 0.0, "dns": "normal", "interfaces": [] });
        assert_eq!(shaping(&v), "No packet loss or bad DNS.");
    }

    #[test]
    fn audio_results() {
        let v = json!({ "played_s": 2.5, "duration_s": 2.5, "loops": 1, "stopped": false,
            "sample_rate": 44100, "channels": 2, "format": "s16le", "converted_from": null });
        assert_eq!(
            audio(&v),
            "Played 2.5 s of 2.5 s into the microphone (44100 Hz, 2 ch, s16le)."
        );
        let v = json!({ "played_s": 7.0, "duration_s": 3.0, "loops": 2, "stopped": true,
            "sample_rate": 16000, "channels": 1, "format": "s16le", "converted_from": "float32" });
        assert_eq!(
            audio(&v),
            "Stopped after 7.0 s of 3.0 s into the microphone (16000 Hz, 1 ch, s16le, converted from float32, 2 passes)."
        );
    }

    #[test]
    fn gamepad_results() {
        let v = json!({ "controllers": [
            { "id": 0, "name": "Xbox Wireless Controller", "vendor": 1118, "product": 2835 },
            { "id": 3, "name": "Pad" }
        ] });
        assert_eq!(
            gamepads(&v),
            "0  Xbox Wireless Controller  045e:0b13\n3  Pad"
        );
        assert!(gamepads(&json!({ "controllers": [] })).starts_with("No game controller"));
        let v = json!({ "controller": { "id": 0, "name": "Pad" }, "reports": 12, "ended": "unplugged" });
        assert_eq!(
            gamepad(&v),
            "Pad stopped driving the device: it was disconnected from this computer (12 reports sent)."
        );
    }

    #[test]
    fn device_rows() {
        let d = json!([{ "name": "P", "status": {"state": "crashed", "reason": "boom"}, "image": {"api": 35, "tag": "google_apis"}, "root": {"mode": "adb"}, "runtime": null }]);
        let t = devices(&d);
        assert!(t.contains("crashed (boom)"));
        assert!(t.contains("35:google_apis"));
        assert!(devices(&json!([])).contains("No devices"));
    }

    /// #123: the selector keeps the minor version and suffix, so it can be
    /// passed back to `--image`.
    #[test]
    fn image_selectors_keep_minor_versions() {
        let sel = |v: Value| image_selector(&v);
        assert_eq!(
            sel(json!({"api": 35, "tag": "google_apis"})),
            "35:google_apis"
        );
        assert_eq!(
            sel(json!({"api": 37, "minor": 0, "tag": "google_apis"})),
            "37.0:google_apis"
        );
        assert_eq!(
            sel(json!({"api": 37, "minor": 2, "suffix": "beta3", "tag": "google_apis_ps16k"})),
            "37.2-beta3:google_apis_ps16k"
        );
    }
}
