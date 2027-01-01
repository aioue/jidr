//! The screen as a short list for AI agents, instead of uiautomator's XML or
//! the XCTest tree: one line for each element that says something or can be
//! used. On a home screen that is about 7% of the XML, which repeats twenty
//! attributes for every layout container.
//!
//! ```text
//! com.example.app: 5 of 48 elements. *=tappable, x,y=center
//! ScrollView #list 360,640 scrollable
//!  TextView "Welcome back" 360,120
//!  *EditText #user hint="Email" 360,300 focused
//!  *Switch "Remember me" 360,420 off
//!  *Button "Sign in" #submit 360,540 disabled
//! ```

use std::fmt::Write;

use serde_json::Value;

/// Longer texts are cut; the full dump has them.
const MAX_TEXT: usize = 200;

/// One element, from either platform.
#[derive(Debug, Default)]
struct Element {
    depth: usize,
    class: String,
    id: String,
    text: String,
    label: String,
    hint: String,
    center: Option<(f64, f64)>,
    tappable: bool,
    scrollable: bool,
    /// `None`: not something to switch.
    checked: Option<bool>,
    selected: bool,
    focused: bool,
    disabled: bool,
    password: bool,
}

impl Element {
    /// Whether it says something or can be used; the rest is layout.
    fn useful(&self) -> bool {
        self.center.is_some()
            && (self.tappable
                || self.scrollable
                || self.focused
                || self.checked.is_some()
                || [&self.text, &self.label, &self.hint]
                    .iter()
                    .any(|t| !t.trim().is_empty()))
    }

    fn write(&self, out: &mut String, depth: usize, scale: f64) {
        let _ = write!(
            out,
            "\n{:depth$}{}{}",
            "",
            if self.tappable { "*" } else { "" },
            self.class
        );
        let mut quoted = |name: &str, v: &str| {
            if !v.trim().is_empty() {
                let _ = write!(out, " {name}{}", quote(v));
            }
        };
        quoted("", &self.text);
        if self.label != self.text {
            quoted(
                if self.text.trim().is_empty() {
                    ""
                } else {
                    "label="
                },
                &self.label,
            );
        }
        if self.hint != self.text && self.hint != self.label {
            quoted("hint=", &self.hint);
        }
        if !self.id.is_empty() {
            let _ = write!(out, " #{}", self.id);
        }
        if let Some((x, y)) = self.center {
            let _ = write!(out, " {:.0},{:.0}", x / scale, y / scale);
        }
        for (on, name) in [
            (self.scrollable, "scrollable"),
            (self.checked == Some(true), "on"),
            (self.checked == Some(false), "off"),
            (self.selected, "selected"),
            (self.focused, "focused"),
            (self.disabled, "disabled"),
            (self.password, "password"),
        ] {
            if on {
                let _ = write!(out, " {name}");
            }
        }
    }
}

/// On one line and in quotes, cut after [`MAX_TEXT`] characters.
fn quote(v: &str) -> String {
    let one_line = v.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = one_line.chars().count();
    if n <= MAX_TEXT {
        return format!("\"{one_line}\"");
    }
    let cut: String = one_line.chars().take(MAX_TEXT).collect();
    format!("\"{cut}…\" ({n} characters)")
}

/// The outline of `elements` in the app `app`. Points are divided by `scale`:
/// 1 for device pixels, the screenshot's scale for points in the screenshot.
fn outline(app: &str, elements: &[Element], scale: f64) -> String {
    let useful = elements.iter().filter(|e| e.useful()).count();
    let app = if app.is_empty() { "Screen" } else { app };
    let mut out = format!("{app}: {useful} of {} elements", elements.len());
    if useful == 0 {
        out.push_str(
            ". Nothing on it has a text or can be tapped by name (a game, a video or a web page?): take a screenshot.",
        );
        return out;
    }
    out.push_str(". *=tappable, x,y=center");
    // The depths of the listed elements above the current one: indenting by
    // those alone keeps what is inside what, without the layout in between.
    let mut above: Vec<usize> = Vec::new();
    for e in elements.iter().filter(|e| e.useful()) {
        while above.last().is_some_and(|d| *d >= e.depth) {
            above.pop();
        }
        e.write(&mut out, above.len(), scale);
        above.push(e.depth);
    }
    out
}

/// uiautomator's XML (`ui.dump`, `physical.ui_dump`) as an outline. `None`
/// when it isn't XML, so the caller can show it as it is.
pub fn android(xml: &str, scale: f64) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let root = doc.root_element();
    let mut elements = Vec::new();
    for n in root.descendants().filter(|n| n.has_tag_name("node")) {
        let s = |name: &str| n.attribute(name).unwrap_or_default().to_owned();
        let on = |name: &str| n.attribute(name) == Some("true");
        elements.push(Element {
            depth: n.ancestors().count(),
            class: short(&s("class"), '.'),
            id: short(&s("resource-id"), '/'),
            text: s("text"),
            label: s("content-desc"),
            hint: s("hint"),
            center: bounds_center(&s("bounds")),
            tappable: on("clickable") || on("long-clickable") || on("checkable"),
            scrollable: on("scrollable"),
            checked: on("checkable").then(|| on("checked")),
            selected: on("selected"),
            focused: on("focused"),
            disabled: n.attribute("enabled") == Some("false"),
            password: on("password"),
        });
    }
    let app = root
        .descendants()
        .find_map(|n| n.attribute("package"))
        .unwrap_or_default();
    Some(outline(app, &elements, scale))
}

/// `simulator.ui_tree`'s answer as an outline.
pub fn ios(tree: &Value, scale: f64) -> String {
    let elements: Vec<Element> = tree["elements"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            let s = |k: &str| match &e[k] {
                Value::String(v) => v.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            let f = |k: &str| e["frame"][k].as_f64();
            let class = s("type");
            let is = |names: &[&str]| names.iter().any(|n| class.eq_ignore_ascii_case(n));
            let switch = is(&["switch", "toggle", "checkBox"]);
            let value = s("value");
            Element {
                depth: e["depth"].as_u64().unwrap_or(0) as usize,
                id: s("identifier"),
                text: s("label"),
                checked: switch.then_some(value == "1"),
                label: if switch { String::new() } else { value },
                center: match (f("x"), f("y"), f("width"), f("height")) {
                    (Some(x), Some(y), Some(w), Some(h)) if w > 0.0 && h > 0.0 => {
                        Some((x + w / 2.0, y + h / 2.0))
                    }
                    _ => None,
                },
                tappable: switch
                    || is(&[
                        "button",
                        "link",
                        "cell",
                        "textField",
                        "secureTextField",
                        "searchField",
                        "slider",
                        "tab",
                        "menuItem",
                        "key",
                        "segmentedControl",
                        "stepper",
                        "textView",
                    ]),
                password: is(&["secureTextField"]),
                selected: e["selected"] == true,
                disabled: e["enabled"] == false,
                class,
                ..Default::default()
            }
        })
        .collect();
    outline(
        tree["bundle_id"].as_str().unwrap_or_default(),
        &elements,
        scale,
    )
}

/// `android.widget.Button` → `Button`, `com.app:id/submit` → `submit`.
fn short(v: &str, sep: char) -> String {
    v.rsplit(sep).next().unwrap_or_default().to_owned()
}

/// The middle of `[left,top][right,bottom]`; `None` for an empty area.
fn bounds_center(bounds: &str) -> Option<(f64, f64)> {
    let n: Vec<f64> = bounds
        .split(['[', ']', ','])
        .filter(|p| !p.is_empty())
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    match n[..] {
        [l, t, r, b] if r > l && b > t => Some(((l + r) / 2.0, (t + b) / 2.0)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A node as uiautomator prints it: every attribute, also the empty ones.
    fn node(set: &[(&str, &str)], children: &str) -> String {
        let mut attrs = String::new();
        for (name, default) in [
            ("index", "0"),
            ("text", ""),
            ("resource-id", ""),
            ("class", "android.widget.FrameLayout"),
            ("package", "com.example.app"),
            ("content-desc", ""),
            ("checkable", "false"),
            ("checked", "false"),
            ("clickable", "false"),
            ("enabled", "true"),
            ("focusable", "false"),
            ("focused", "false"),
            ("scrollable", "false"),
            ("long-clickable", "false"),
            ("password", "false"),
            ("selected", "false"),
            ("bounds", "[0,0][720,1280]"),
            ("hint", ""),
        ] {
            let v = set
                .iter()
                .find(|(n, _)| *n == name)
                .map_or(default, |s| s.1);
            attrs.push_str(&format!(" {name}=\"{v}\""));
        }
        format!("<node{attrs}>{children}</node>")
    }

    fn login() -> String {
        let user = node(
            &[
                ("class", "android.widget.EditText"),
                ("resource-id", "com.example.app:id/user"),
                ("hint", "Email"),
                ("clickable", "true"),
                ("focused", "true"),
                ("bounds", "[40,280][680,320]"),
            ],
            "",
        );
        let remember = node(
            &[
                ("class", "android.widget.Switch"),
                ("text", "Remember me"),
                ("checkable", "true"),
                ("bounds", "[40,400][680,440]"),
            ],
            "",
        );
        let submit = node(
            &[
                ("class", "android.widget.Button"),
                ("text", "Sign in"),
                ("content-desc", "Sign in &amp; go"),
                ("resource-id", "com.example.app:id/submit"),
                ("clickable", "true"),
                ("enabled", "false"),
                ("bounds", "[40,500][680,580]"),
            ],
            "",
        );
        let hidden = node(&[("text", "gone"), ("bounds", "[0,0][0,0]")], "");
        let list = node(
            &[
                ("class", "android.widget.ScrollView"),
                ("resource-id", "com.example.app:id/list"),
                ("scrollable", "true"),
            ],
            &node(&[], &format!("{user}{remember}{submit}{hidden}")),
        );
        let title = node(
            &[
                ("class", "android.widget.TextView"),
                ("text", "Welcome\nback"),
                ("bounds", "[0,0][720,100]"),
            ],
            "",
        );
        format!(
            "<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation=\"0\">{}</hierarchy>",
            node(&[], &format!("{list}{title}"))
        )
    }

    #[test]
    fn android_screens_list_what_can_be_read_or_used() {
        assert_eq!(
            android(&login(), 1.0).unwrap(),
            "com.example.app: 5 of 8 elements. *=tappable, x,y=center
ScrollView #list 360,640 scrollable
 *EditText hint=\"Email\" #user 360,300 focused
 *Switch \"Remember me\" 360,420 off
 *Button \"Sign in\" label=\"Sign in & go\" #submit 360,540 disabled
TextView \"Welcome back\" 360,50"
        );
    }

    #[test]
    fn points_follow_the_scale_of_the_screenshot() {
        let half = android(&login(), 2.0).unwrap();
        assert!(half.contains("#submit 180,270"), "{half}");
    }

    #[test]
    fn a_screen_without_names_says_to_look_at_it() {
        let xml = format!("<hierarchy>{}</hierarchy>", node(&[], ""));
        let text = android(&xml, 1.0).unwrap();
        assert!(
            text.starts_with("com.example.app: 0 of 1 elements"),
            "{text}"
        );
        assert!(text.contains("screenshot"), "{text}");
        assert!(android("not xml", 1.0).is_none());
    }

    #[test]
    fn long_texts_are_cut_and_say_so() {
        let xml = format!(
            "<hierarchy>{}</hierarchy>",
            node(&[("text", &"é".repeat(900))], "")
        );
        let text = android(&xml, 1.0).unwrap();
        assert!(text.contains("é…\" (900 characters)"), "{text}");
        assert!(text.chars().count() < 350, "{text}");
    }

    #[test]
    fn ios_trees_use_the_same_format() {
        let frame = json!({ "x": 30.0, "y": 60.0, "width": 300.0, "height": 120.0 });
        let e = |depth: u32, ty: &str, label: &str, value: Value| {
            json!({ "type": ty, "identifier": "", "label": label, "value": value, "frame": frame,
                    "enabled": true, "selected": false, "depth": depth })
        };
        let tree = json!({ "bundle_id": "com.example.ios", "units": "pixels", "elements": [
            e(0, "application", "Demo", Value::Null),
            e(1, "other", "", Value::Null),
            e(2, "button", "Save", Value::Null),
            e(2, "switch", "Alerts", json!("1")),
            e(2, "textField", "", json!("Ada")),
        ]});
        assert_eq!(
            ios(&tree, 3.0),
            "com.example.ios: 4 of 5 elements. *=tappable, x,y=center
application \"Demo\" 60,40
 *button \"Save\" 60,40
 *switch \"Alerts\" 60,40 on
 *textField \"Ada\" 60,40"
        );
    }
}
