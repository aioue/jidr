//! Typed device tools: screenshot, touch, keys, UI dump. Every one goes
//! through the daemon (D53): emulators through `media.screenshot`,
//! `input.*`, `key.press` and `ui.dump`; USB phones through `physical.*`
//! (#92); iOS simulators through `simulator.*` (D50). MCP reaches no
//! emulator gRPC or adb of its own, so it works the same against a daemon on
//! another machine.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine;
use jidr_client::{Client, outline};
use jidr_core::{JidrError, JidrResult};
use serde_json::{Value, json};

/// Screenshots are fitted in a box of this size (plan: PNG ≤ 1024 px).
pub const SHOT_BOX: u32 = 1024;

/// What kind of device a name turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A running Jidr emulator.
    Emulator,
    /// A ready USB phone (#92).
    Phone,
    /// A booted iOS simulator (D50).
    Simulator,
}

/// A screenshot as the tools return it.
#[derive(Debug, Clone)]
pub struct Shot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The screen's own size in pixels, rotation applied.
    pub screen: (u32, u32),
}

pub struct DeviceIo {
    client: Arc<Client>,
    kind: Kind,
    /// What the daemon resolves: a device name or id, a phone's serial or a
    /// simulator's UDID.
    device: String,
    /// A simulator's full screen size, once a screenshot has shown it.
    sim_size: OnceLock<(u32, u32)>,
    /// Commands a remote server is known to have (`require_command`), shared
    /// by every tool call of one MCP server.
    checked: Checked,
}

/// The commands a remote server is known to have.
pub type Checked = Arc<Mutex<HashSet<&'static str>>>;

impl DeviceIo {
    pub fn new(
        client: Arc<Client>,
        kind: Kind,
        device: impl Into<String>,
        checked: Checked,
    ) -> Self {
        Self {
            client,
            kind,
            device: device.into(),
            sim_size: OnceLock::new(),
            checked,
        }
    }

    async fn call(&self, what: Op, mut params: Value) -> JidrResult<Value> {
        params["device"] = json!(self.device);
        let method = method(self.kind, what);
        self.require(method).await?;
        self.client.call(method, params).await
    }

    /// On a remote host, which may run an older release, checks (once) that
    /// the server has the input and UI commands (D53).
    async fn require(&self, method: &'static str) -> JidrResult<()> {
        let input = method.starts_with("input.") || method == "ui.dump";
        let known = || self.checked.lock().unwrap_or_else(|e| e.into_inner());
        if !input || !self.client.is_remote() || known().contains(method) {
            return Ok(());
        }
        self.client.require_command(method).await?;
        known().insert(method);
        Ok(())
    }

    /// The current screen size in device pixels, rotation applied.
    pub async fn screen_size(&self) -> JidrResult<(u32, u32)> {
        if self.kind == Kind::Simulator {
            if let Some(size) = self.sim_size.get() {
                return Ok(*size);
            }
            return Ok(self.screenshot().await?.screen);
        }
        let v = self.call(Op::Screen, json!({})).await?;
        size_of(&v).ok_or_else(|| JidrError::unexpected(format!("no screen size in {v}")))
    }

    /// A PNG fitted in `SHOT_BOX`.
    pub async fn screenshot(&self) -> JidrResult<Shot> {
        let v = self
            .call(
                Op::Screenshot,
                json!({ "inline": true, "max_size": SHOT_BOX }),
            )
            .await?;
        let shot = shot_of(&v)?;
        if self.kind == Kind::Simulator {
            let _ = self.sim_size.set(shot.screen);
        }
        Ok(shot)
    }

    pub async fn tap(&self, x: u32, y: u32) -> JidrResult<()> {
        self.call(Op::Tap, json!({ "x": x, "y": y }))
            .await
            .map(|_| ())
    }

    pub async fn swipe(&self, from: (u32, u32), to: (u32, u32), ms: u32) -> JidrResult<()> {
        let p = json!({ "x1": from.0, "y1": from.1, "x2": to.0, "y2": to.1, "duration_ms": ms });
        self.call(Op::Swipe, p).await.map(|_| ())
    }

    /// Types into the focused field. Simulators type any text (XCTest
    /// `typeText`); Android goes through `input text`, ASCII only.
    pub async fn type_text(&self, text: &str) -> JidrResult<()> {
        if text.is_empty() {
            return Ok(());
        }
        if self.kind != Kind::Simulator
            && !text.chars().all(|c| c.is_ascii() && !c.is_ascii_control())
        {
            return Err(JidrError::usage(
                "type_text supports printable ASCII; paste other text with command_run clipboard commands",
            ));
        }
        self.call(Op::Text, json!({ "text": text }))
            .await
            .map(|_| ())
    }

    /// A key by its web name (`GoHome`, `GoBack`, `AppSwitch`, `Enter`, `Power`, …).
    pub async fn press_key(&self, key: &str) -> JidrResult<()> {
        self.call(Op::Key, json!({ "key": key })).await.map(|_| ())
    }

    /// The UI hierarchy: uiautomator XML on Android, the XCTest element
    /// tree as JSON on a simulator.
    pub async fn ui_dump(&self) -> JidrResult<String> {
        let v = self.call(Op::Ui, json!({})).await?;
        if self.kind == Kind::Simulator {
            return Ok(serde_json::to_string_pretty(&v).unwrap_or_default());
        }
        v["xml"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| JidrError::unexpected("the daemon returned no UI hierarchy"))
    }

    /// What is on the screen in a few lines ([`outline`]), its points in
    /// screenshot space, which is what `tap` takes.
    pub async fn ui_outline(&self) -> JidrResult<String> {
        let scale = |(w, h)| shot_scale(w, h);
        if self.kind == Kind::Simulator {
            let tree = self.call(Op::Ui, json!({})).await?;
            return Ok(outline::ios(&tree, scale(self.screen_size().await?)));
        }
        let xml = self.ui_dump().await?;
        let scale = scale(self.screen_size().await?);
        // Not XML: as it came, so what went wrong shows.
        Ok(outline::android(&xml, scale).unwrap_or(xml))
    }
}

/// Every daemon command the device tools call.
pub fn commands() -> Vec<&'static str> {
    let ops = [
        Op::Screenshot,
        Op::Screen,
        Op::Tap,
        Op::Swipe,
        Op::Text,
        Op::Key,
        Op::Ui,
    ];
    [Kind::Emulator, Kind::Phone, Kind::Simulator]
        .into_iter()
        .flat_map(|k| ops.into_iter().map(move |o| method(k, o)))
        .collect()
}

/// The command for `what` on this kind of device.
fn method(kind: Kind, what: Op) -> &'static str {
    use Kind::*;
    use Op::*;
    match (kind, what) {
        (Emulator, Screenshot) => "media.screenshot",
        (Emulator, Screen) => "input.screen",
        (Emulator, Tap) => "input.tap",
        (Emulator, Swipe) => "input.swipe",
        (Emulator, Text) => "input.text",
        (Emulator, Key) => "key.press",
        (Emulator, Ui) => "ui.dump",
        (Phone, Screenshot) => "physical.screenshot",
        (Phone, Screen) => "physical.screen",
        (Phone, Tap) => "physical.tap",
        (Phone, Swipe) => "physical.swipe",
        (Phone, Text) => "physical.text",
        (Phone, Key) => "physical.key",
        (Phone, Ui) => "physical.ui_dump",
        (Simulator, Screenshot) => "simulator.screenshot",
        // Simulators learn their size from a screenshot.
        (Simulator, Screen) => "simulator.screenshot",
        (Simulator, Tap) => "simulator.tap",
        (Simulator, Swipe) => "simulator.swipe",
        (Simulator, Text) => "simulator.text",
        (Simulator, Key) => "simulator.key",
        (Simulator, Ui) => "simulator.ui_tree",
    }
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Screenshot,
    Screen,
    Tap,
    Swipe,
    Text,
    Key,
    Ui,
}

/// `{width, height}`.
fn size_of(v: &Value) -> Option<(u32, u32)> {
    let w = u32::try_from(v["width"].as_u64()?).ok()?;
    let h = u32::try_from(v["height"].as_u64()?).ok()?;
    Some((w, h))
}

/// An inline screenshot answer: `{png, width, height, screen?}`. Without
/// `screen` the image is the screen's own size.
pub fn shot_of(v: &Value) -> JidrResult<Shot> {
    let png = v["png"]
        .as_str()
        .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
        .ok_or_else(|| JidrError::unexpected("the daemon returned no screenshot"))?;
    let (width, height) = size_of(v).unwrap_or((0, 0));
    let screen = size_of(&v["screen"]).unwrap_or((width, height));
    Ok(Shot {
        png,
        width,
        height,
        screen,
    })
}

/// Scale from screenshot space to device pixels for a screen of `w`×`h`
/// fitted in `SHOT_BOX`.
pub fn shot_scale(w: u32, h: u32) -> f64 {
    let fit = (f64::from(SHOT_BOX) / f64::from(w.max(1)))
        .min(f64::from(SHOT_BOX) / f64::from(h.max(1)))
        .min(1.0);
    1.0 / fit
}

/// Maps a point given in screenshot space to device pixels, clamped.
pub fn to_device(p: (f64, f64), screen: (u32, u32)) -> (u32, u32) {
    let s = shot_scale(screen.0, screen.1);
    let clamp =
        |v: f64, max: u32| (v * s).round().clamp(0.0, f64::from(max.saturating_sub(1))) as u32;
    (clamp(p.0, screen.0), clamp(p.1, screen.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_answers_decode() {
        let png = b"\x89PNG fake".to_vec();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let s = shot_of(&json!({
            "png": b64, "width": 461, "height": 1024,
            "screen": { "width": 1080, "height": 2400 }
        }))
        .unwrap();
        assert_eq!(
            (s.png, s.width, s.height, s.screen),
            (png, 461, 1024, (1080, 2400))
        );
        let s = shot_of(&json!({ "png": "", "width": 40, "height": 100 })).unwrap();
        assert_eq!(s.screen, (40, 100), "unscaled: the image is the screen");
        assert!(shot_of(&json!({ "width": 1 })).is_err());
    }

    #[test]
    fn each_kind_has_its_commands() {
        assert_eq!(method(Kind::Emulator, Op::Tap), "input.tap");
        assert_eq!(method(Kind::Emulator, Op::Key), "key.press");
        assert_eq!(method(Kind::Emulator, Op::Ui), "ui.dump");
        assert_eq!(method(Kind::Phone, Op::Screen), "physical.screen");
        assert_eq!(method(Kind::Phone, Op::Ui), "physical.ui_dump");
        assert_eq!(method(Kind::Simulator, Op::Ui), "simulator.ui_tree");
    }

    #[test]
    fn screenshot_space_maps_to_device_pixels() {
        // 1080×2400 fits 1024 tall: 460.8 wide, scale 2.34375.
        assert!((shot_scale(1080, 2400) - 2.34375).abs() < 1e-9);
        assert_eq!(to_device((230.0, 512.0), (1080, 2400)), (539, 1200));
        assert_eq!(
            to_device((5000.0, -3.0), (1080, 2400)),
            (1079, 0),
            "clamped"
        );
        // Small screens aren't upscaled.
        assert_eq!(shot_scale(720, 1000), 1.0);
    }
}
