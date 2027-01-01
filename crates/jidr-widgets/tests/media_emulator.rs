//! Phase 10a: a screenshot is a PNG of the screen, and a recording passes
//! ffprobe (h264, its length ± 2 s, ≥ 30 × seconds × 0.9 frames): 30 seconds,
//! or 5 minutes with `JIDR_TEST_LONG_RECORDING=1`, as `cargo xtask e2e-mac`
//! sets before a release.
//! #28: the emulator streams audio in the format the recorder asks for, and
//! recordings carry an AAC track as long as the video (the long one is
//! mostly silence, so it also checks the audio doesn't drift).
#![cfg(feature = "emulator")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;
use std::time::Duration;

use jidr_widgets::media::audio;
use serde_json::{Value, json};

/// ffprobe's JSON for the first stream of `kind` (`v` or `a`) and the format.
fn probe(path: &Path, kind: &str) -> Value {
    let probe = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", &format!("{kind}:0")])
        .args(if kind == "v" {
            &["-count_frames"][..]
        } else {
            &[][..]
        })
        .args([
            "-show_entries",
            "stream=codec_name,nb_read_frames,duration,width,height,sample_rate,channels",
            "-show_entries",
            "format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .expect("ffprobe on PATH");
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let v: Value = serde_json::from_slice(&probe.stdout).unwrap();
    println!("ffprobe {kind}: {v}");
    v
}

/// The audio track has sound in it (not only the silence that fills gaps).
fn loud(path: &Path) -> bool {
    let pcm = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", "-"])
        .output()
        .expect("ffmpeg on PATH")
        .stdout;
    pcm.as_chunks::<2>()
        .0
        .iter()
        .any(|s| i16::from_le_bytes(*s).unsigned_abs() > 1_000)
}

fn secs(v: &Value) -> f64 {
    v.as_str().unwrap().parse().unwrap()
}

/// Makes the guest play a sound: an incoming call rings. Stock images have
/// no ringtone set (telecom logs `isRingtonePresent=false` and stays
/// silent), so one of the image's own sounds becomes the ringtone first.
/// A new device lists them only when its first media scan is done, which can
/// be half a minute after the boot; if none turn up, the call stays silent.
async fn ring(env: &common::Env) {
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    let rows = loop {
        let rows =
            env.shell("content query --uri content://media/internal/audio/media --projection _id");
        if rows.contains("_id=") || std::time::Instant::now() > deadline {
            break rows;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    if let Some(id) = rows
        .split("_id=")
        .nth(1)
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
    {
        env.shell(&format!(
            "settings put system ringtone content://media/internal/audio/media/{id}"
        ));
    }
    env.call("phone.call", json!({ "number": "5551234" })).await;
}

async fn hang_up(env: &common::Env) {
    env.call(
        "phone.call",
        json!({ "number": "5551234", "action": "reject" }),
    )
    .await;
}

type Rgb = Vec<[u8; 3]>;

/// A PNG's size and its pixels.
fn pixels(bytes: &[u8]) -> Option<((u32, u32), Rgb)> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let rgb = buf[..info.buffer_size()]
        .chunks_exact(info.color_type.samples())
        .map(|p| [p[0], p[1], p[2]])
        .collect();
    Some(((info.width, info.height), rgb))
}

/// `media.screenshot` shows what Android's own `screencap` shows, and not the
/// same picture upside down: the size alone can't tell a turn to the left
/// from one to the right. Polled for 30 s, as the screen may still animate.
async fn shot_matches_screencap(env: &common::Env, what: &str) {
    let path = env.tmp.path().join("turned.png");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut last = String::new();
    while std::time::Instant::now() < deadline {
        env.call("media.screenshot", json!({ "path": path })).await;
        let shot = pixels(&std::fs::read(&path).unwrap()).unwrap();
        let cap = std::process::Command::new(&env.info.adb_path)
            .args(["-s", &env.info.adb_serial, "exec-out", "screencap", "-p"])
            .output()
            .unwrap();
        last = match pixels(&cap.stdout) {
            Some(cap) if cap.0 == shot.0 => {
                let apart = |turned: bool| -> u64 {
                    let n = cap.1.len();
                    (0..n)
                        .map(|i| {
                            let j = if turned { n - 1 - i } else { i };
                            (0..3)
                                .map(|c| u64::from(shot.1[i][c].abs_diff(cap.1[j][c])))
                                .sum::<u64>()
                        })
                        .sum()
                };
                let (same, upside_down) = (apart(false), apart(true));
                // Well apart: Settings isn't symmetric, and the clock may tick.
                if same * 2 < upside_down {
                    return;
                }
                format!("off by {same} as it is, by {upside_down} upside down")
            }
            Some(cap) => format!("{:?}, screencap {:?}", shot.0, cap.0),
            None => String::from_utf8_lossy(&cap.stderr).into_owned(),
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("{what}: the screenshot isn't what screencap shows: {last}");
}

#[tokio::test(flavor = "multi_thread")]
async fn media_screenshot_and_recording() {
    let env = common::Env::boot("widgets10a").await;

    // Screenshot.
    let png = env.tmp.path().join("shot.png");
    let s = env.call("media.screenshot", json!({ "path": png })).await;
    assert_eq!(s["path"], json!(png));
    let bytes = std::fs::read(&png).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(
        (s["width"].as_u64(), s["height"].as_u64()),
        (Some(720), Some(1280)),
        "{s}"
    );

    // D53: inline, fitted in a box, with the screen's own size.
    let s = env
        .call(
            "media.screenshot",
            json!({ "inline": true, "max_size": 640 }),
        )
        .await;
    assert!(
        s["png"].as_str().unwrap().starts_with("iVBORw0KGgo"),
        "base64 PNG"
    );
    let (w, h) = (s["width"].as_u64().unwrap(), s["height"].as_u64().unwrap());
    assert!(
        (638..=640).contains(&h) && (358..=360).contains(&w),
        "{w}×{h}"
    );
    assert_eq!(s["screen"], json!({ "width": 720, "height": 1280 }));
    assert!(s.get("path").is_none());

    // A screen that Android turns while the device stays upright: the image
    // and the space input.tap uses are both turned.
    env.open_settings().await;
    env.shell("settings put system accelerometer_rotation 0");
    env.shell("settings put system user_rotation 1");
    env.eventually_shell(
        "the screen turned",
        common::WINDOW_STATE,
        common::WINDOW_LINES,
        "user_rotation is 1",
        |out| common::rotation_in(out) == Some(1),
    )
    .await;
    let screen = env.call("input.screen", json!({})).await;
    assert_eq!(screen, json!({ "width": 1280, "height": 720 }));
    let s = env
        .call("media.screenshot", json!({ "inline": true }))
        .await;
    assert_eq!((&s["width"], &s["height"]), (&json!(1280), &json!(720)));
    shot_matches_screencap(&env, "a screen turned by user_rotation").await;
    env.shell("settings put system user_rotation 0");
    env.eventually_shell(
        "the screen upright again",
        common::WINDOW_STATE,
        common::WINDOW_LINES,
        "user_rotation is 0",
        |out| common::rotation_in(out) == Some(0),
    )
    .await;
    // The other way round: the device lies on its side and Android, with
    // auto-rotate off, keeps the screen upright.
    env.call("sensor.rotate", json!({ "angle": 90 })).await;
    shot_matches_screencap(&env, "a device turned with auto-rotate off").await;
    env.call("sensor.rotate", json!({ "angle": 0 })).await;
    env.shell("input keyevent KEYCODE_HOME");

    // #28: the recorder's audio feed on a real emulator (gRPC only: any OS).
    // `streamAudio` doesn't answer until the guest plays something, and a
    // headless emulator may never play anything, so nothing here waits on
    // the call: the feed is polled for 10 s, and silence isn't a failure.
    let (port, token) = (env.info.grpc_port, env.info.grpc_token.clone());
    let open = async move {
        jidr_backend::grpc::connect_port(port, &token)
            .await?
            .0
            .stream_audio(audio::format_pb())
            .await
            .map(tonic::Response::into_inner)
            .map_err(|s| jidr_backend::grpc::status_error("streamAudio", s))
    };
    let feed = audio::Feed::spawn("widgets10a".into(), open, Default::default());
    ring(&env).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut got = 0usize;
    while got == 0 && !feed.failed() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        got += feed.drain().map(|(_, pcm)| pcm.len()).sum::<usize>();
    }
    // A refusal is the recorder's video-only case (logged), not a failure
    // here; on macOS the recording below must have its audio.
    println!(
        "audio from the emulator in 10 s: {got} bytes (refused: {})",
        feed.failed()
    );
    drop(feed);
    hang_up(&env).await;

    // Off macOS the emulator records WebM itself, up to 180 s (D55).
    if !cfg!(target_os = "macos") {
        let err = env
            .client
            .run(
                "media.record",
                json!({ "device": env.device, "path": env.tmp.path().join("a.mp4"), "max_seconds": 1 }),
                |_| {},
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, jidr_core::ErrorCode::Usage, "{err}");
        assert!(err.message.contains(".webm"), "{err}");

        // A path with a space, as the default ones have.
        let webm = env.tmp.path().join("my recording.webm");
        let rec = env
            .run(
                "media.record",
                json!({ "path": webm, "max_seconds": 4, "fps": 30 }),
            )
            .await;
        println!("webm recording: {rec}");
        assert_eq!(rec["format"], "webm", "{rec}");
        assert_eq!(rec["max_seconds"], 4, "{rec}");
        let v = probe(&webm, "v");
        let codec = v["streams"][0]["codec_name"].as_str().unwrap_or_default();
        assert!(matches!(codec, "vp9" | "vp8"), "{v}");
        assert_eq!(v["streams"][0]["width"], 720, "{v}");
        let duration = secs(&v["format"]["duration"]);
        assert!((3.0..=5.5).contains(&duration), "duration {duration}");

        // Longer than the emulator's 180 s: capped, not refused.
        let long = env.tmp.path().join("long.webm");
        let (rec, ()) = tokio::join!(
            env.run("media.record", json!({ "path": long, "max_seconds": 3600 })),
            async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                env.call("media.record_stop", json!({})).await;
            }
        );
        assert_eq!(rec["max_seconds"], 180, "{rec}");
        assert!(long.exists());
        env.stop().await;
        return;
    }

    // A short recording with a ringing call has an AAC track as long as the
    // video, with sound in it.
    let short = env.tmp.path().join("audio.mp4");
    let (rec, ()) = tokio::join!(
        env.run(
            "media.record",
            json!({ "path": short, "max_seconds": 8, "fps": 30 }),
        ),
        async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            ring(&env).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
            hang_up(&env).await;
        }
    );
    println!("audio recording: {rec}");
    assert_eq!(rec["audio"], true, "{rec}");
    let a = probe(&short, "a");
    assert_eq!(a["streams"][0]["codec_name"], "aac", "{a}");
    assert_eq!(a["streams"][0]["sample_rate"], "48000");
    assert_eq!(a["streams"][0]["channels"], 2);
    let video_s = secs(&a["format"]["duration"]);
    let audio_s = secs(&a["streams"][0]["duration"]);
    assert!((7.0..=9.0).contains(&video_s), "duration {video_s}");
    assert!(
        (audio_s - video_s).abs() < 0.5,
        "audio {audio_s} s, file {video_s} s"
    );
    assert!(loud(&short), "the ringtone isn't in the recording");

    // `audio: false` is video-only.
    let silent = env.tmp.path().join("silent.mp4");
    let rec = env
        .run(
            "media.record",
            json!({ "path": silent, "max_seconds": 2, "audio": false }),
        )
        .await;
    assert_eq!(rec["audio"], false, "{rec}");
    let a = probe(&silent, "a");
    assert_eq!(a["streams"], json!([]), "{a}");

    // Recording at a constant 30 fps (the last frame repeats while the screen is still).
    // The full five minutes are for the release gate: they were a fifth of a
    // local run of all emulator tests.
    let seconds = if std::env::var_os("JIDR_TEST_LONG_RECORDING").is_some() {
        300
    } else {
        30
    };
    let least_frames = seconds * 30 * 9 / 10;
    let mp4 = env.tmp.path().join("rec.mp4");
    let started = std::time::Instant::now();
    let rec = env
        .run(
            "media.record",
            json!({ "path": mp4, "max_seconds": seconds, "fps": 30 }),
        )
        .await;
    println!(
        "recorded in {:.1} s: {rec}",
        started.elapsed().as_secs_f64()
    );
    assert!(rec["frames"].as_u64().unwrap() >= least_frames, "{rec}");
    assert_eq!(rec["audio"], true, "{rec}");

    let v = probe(&mp4, "v");
    let stream = &v["streams"][0];
    assert_eq!(stream["codec_name"], "h264");
    let duration: f64 = v["format"]["duration"].as_str().unwrap().parse().unwrap();
    assert!(
        (duration - seconds as f64).abs() <= 2.0,
        "duration {duration}"
    );
    let frames: u64 = stream["nb_read_frames"].as_str().unwrap().parse().unwrap();
    assert!(frames >= least_frames, "frames {frames}");
    // Mostly silence: the audio still ends with the video.
    let a = probe(&mp4, "a");
    let audio_s = secs(&a["streams"][0]["duration"]);
    assert!(
        (audio_s - duration).abs() < 0.5,
        "audio {audio_s} s, file {duration} s"
    );

    env.stop().await;
}
