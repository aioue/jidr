//! Measures a screen stream for gate 0b (#140, D53). Not shipped.
//!
//! Opens a device's screen through a host from `hosts.json` (`--host`), or
//! the local daemon when `--host` is left out, holds it for `--seconds`
//! while acking each frame as it arrives, and prints one JSON line: frames
//! a second, Mbit/s, frame sizes, jitter and the link's round trip.
//!
//! ```text
//! cargo run -p jidr-client --example screen_probe -- --host mini --device Pixel --size 400
//! ```
//!
//! - `fps` and `mbit_s` are over the whole hold, from the `stream.open`
//!   answer to the end; `mbit_s` counts the data frames as framed (5-byte
//!   frame header, 16-byte prefix, JPEG).
//! - `frame_bytes` are the JPEGs' sizes.
//! - `jitter_ms` is each frame's arrival minus its `captured_ms`, both
//!   relative to the first frame: how much later than the first frame it
//!   took to arrive.
//! - `rtt_ms` is the median of 5 `daemon.status` calls made before the
//!   stream opens.

use std::time::{Duration, Instant};

use clap::Parser;
use jidr_client::Client;
use jidr_client::stream::{ScreenEvent, ScreenOpen};
use jidr_core::JidrPaths;
use jidr_core::stream::{SCREEN_HEADER_LEN, TARGET_EMULATOR};
use serde_json::{Value, json};

#[derive(Parser)]
#[command(about = "Measure a screen stream (gate 0b)")]
struct Args {
    /// A host from `jidr remote list`; the local daemon when left out.
    #[arg(long)]
    host: Option<String>,
    /// The device: a Jidr device, a phone's serial or a simulator's UDID.
    #[arg(long)]
    device: String,
    /// `emulator`, `physical` or `simulator`.
    #[arg(long, default_value = TARGET_EMULATOR)]
    target: String,
    /// The longest side of the frames asked for: 400 or 800.
    #[arg(long, default_value_t = 400, value_parser = size)]
    size: u32,
    /// How long to hold the stream, in seconds.
    #[arg(long, default_value_t = 30)]
    seconds: u64,
}

fn size(s: &str) -> Result<u32, String> {
    match s {
        "400" => Ok(400),
        "800" => Ok(800),
        _ => Err("use 400 or 800".into()),
    }
}

/// How many `daemon.status` calls time the link's round trip.
const PINGS: usize = 5;
/// A data frame's own header: the 4-byte length and the type byte.
const FRAME_HEADER: u64 = 5;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let paths = JidrPaths::discover()?;
    let client = match &args.host {
        Some(host) => Client::connect_host(&paths, host, "screen-probe").await?,
        None => Client::connect(&paths.endpoint(), "screen-probe").await?,
    };

    let mut rtts = Vec::with_capacity(PINGS);
    for _ in 0..PINGS {
        let sent = Instant::now();
        client.call("daemon.status", json!({})).await?;
        rtts.push(ms(sent.elapsed()));
    }

    let screen = client
        .open_screen(ScreenOpen {
            target: args.target.clone(),
            device: args.device.clone(),
            max_width: Some(args.size),
            max_height: Some(args.size),
            fps: None,
            watch_only: false,
        })
        .await?;
    let info = screen.info().clone();
    let (mut reader, mut writer) = screen.split();
    let opened = Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(args.seconds);

    let mut sizes = Vec::new();
    let mut jitter = Vec::new();
    let mut wire = 0u64;
    let mut first: Option<(Instant, u32)> = None;
    let mut shown = None;
    let mut closed = None;
    loop {
        let Ok(event) = tokio::time::timeout_at(deadline, reader.next()).await else {
            break;
        };
        match event? {
            ScreenEvent::Frame { header, bytes } => {
                let arrived = Instant::now();
                writer.ack(header.seq).await?;
                let (at, captured) = *first.get_or_insert((arrived, header.captured_ms));
                let late = ms(arrived - at) - f64::from(header.captured_ms.wrapping_sub(captured));
                jitter.push(late);
                sizes.push(bytes.len() as f64);
                wire += FRAME_HEADER + SCREEN_HEADER_LEN as u64 + bytes.len() as u64;
                shown = Some((header.width, header.height));
            }
            ScreenEvent::Close(close) => {
                closed = Some(close);
                break;
            }
        }
    }
    let held = opened.elapsed().as_secs_f64();
    let _ = writer.close().await;

    let frames = sizes.len();
    let report = json!({
        "host": args.host,
        "target": info.target,
        "device": args.device,
        "size": args.size,
        "codec": info.codec,
        "device_size": [info.width, info.height],
        "frame_size": shown.map(|(w, h)| [w, h]),
        "seconds": round1(held),
        "frames": frames,
        "fps": round1(frames as f64 / held),
        "mbit_s": round1(wire as f64 * 8.0 / held / 1e6),
        "frame_bytes": spread(&mut sizes, &[("min", 0.0), ("median", 0.5), ("max", 1.0)]),
        "jitter_ms": spread(&mut jitter, &[("median", 0.5), ("p95", 0.95), ("max", 1.0)]),
        "rtt_ms": spread(&mut rtts, &[("median", 0.5)])["median"],
        "closed": closed,
    });
    println!("{report}");
    Ok(())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// The named quantiles of `values` (0 the smallest, 1 the largest), each
/// rounded to a tenth; `null` for no values.
fn spread(values: &mut [f64], quantiles: &[(&str, f64)]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    values.sort_by(f64::total_cmp);
    let last = values.len() - 1;
    let out = quantiles
        .iter()
        .map(|(name, q)| {
            let at = ((last as f64) * q).round() as usize;
            let v = values.get(at.min(last)).copied().unwrap_or_default();
            ((*name).to_owned(), json!(round1(v)))
        })
        .collect();
    Value::Object(out)
}
