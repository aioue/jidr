//! What an AI agent pays for is the size of an answer, so this finds commands
//! by words and keeps only the fields that were asked for. Shared by the CLI
//! (`jidr commands`, `--fields`) and MCP (`command_list`, `command_run`).

use jidr_core::provider::{CommandSpec, PathDir};
use serde_json::{Map, Value};

/// `device.start: Start a device [job]`: a command on one line.
pub fn command_line(c: &CommandSpec) -> String {
    let flags: Vec<&str> = [(c.long_running, "job"), (c.destructive, "destructive")]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
    let flags = if flags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", flags.join(", "))
    };
    format!("{}: {}{flags}", c.id, c.label)
}

/// A command and its params, one a line: what its JSON schema says, in about
/// half the size. `?` marks an optional param.
pub fn describe(c: &CommandSpec) -> String {
    let mut out = command_line(c);
    let required: Vec<&str> = c.params["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let params = c.params["properties"].as_object();
    for (name, schema) in params.into_iter().flatten() {
        let optional = if required.contains(&name.as_str()) {
            ""
        } else {
            "?"
        };
        out.push_str(&format!("\n  {name}{optional} {}", kind(schema, &c.params)));
        match schema.get("default") {
            None | Some(Value::Null) => {}
            Some(d) => out.push_str(&format!(" = {d}")),
        }
        if let Some(d) = schema["description"].as_str() {
            let one_line = d.split_whitespace().collect::<Vec<_>>().join(" ");
            out.push_str(&format!(": {one_line}"));
        }
        match c.paths.get(name) {
            Some(PathDir::In) => out.push_str(" (a file it reads)"),
            Some(PathDir::Out) => out.push_str(" (a file it writes)"),
            None => {}
        }
    }
    if params.is_none_or(Map::is_empty) {
        out.push_str("\n  no params");
    }
    out
}

/// A schema's type in a few words: `integer`, `adb|magisk|none`, `[string]`,
/// `{lat: number, lon: number}`. `root` holds the `$defs`.
fn kind(schema: &Value, root: &Value) -> String {
    if let Some(name) = schema["$ref"]
        .as_str()
        .and_then(|r| r.strip_prefix("#/$defs/"))
    {
        return kind(&root["$defs"][name], root);
    }
    if let Some(v) = schema.get("const") {
        return plain(v);
    }
    if let Some(values) = schema["enum"].as_array() {
        return join(values.iter().filter(|v| !v.is_null()).map(plain));
    }
    if let Some(any) = schema["anyOf"].as_array().or(schema["oneOf"].as_array()) {
        return join(
            any.iter()
                .filter(|s| s["type"] != "null")
                .map(|s| kind(s, root)),
        );
    }
    let types = match &schema["type"] {
        Value::Array(types) => join(types.iter().filter(|t| *t != "null").map(plain)),
        Value::String(t) => t.clone(),
        _ => "any".into(),
    };
    match types.as_str() {
        "array" => format!("[{}]", kind(&schema["items"], root)),
        "object" => match schema["properties"].as_object() {
            None => types,
            Some(props) => {
                let required = schema["required"].as_array();
                let fields: Vec<String> = props
                    .iter()
                    .map(|(name, s)| {
                        let known = required.is_some_and(|r| r.iter().any(|n| n == name.as_str()));
                        let optional = if known { "" } else { "?" };
                        format!("{name}{optional}: {}", kind(s, root))
                    })
                    .collect();
                format!("{{{}}}", fields.join(", "))
            }
        },
        _ => types,
    }
}

fn plain(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

fn join(parts: impl Iterator<Item = String>) -> String {
    parts.collect::<Vec<_>>().join("|")
}

/// [`describe`] when no more than this many commands match.
const DESCRIBED: usize = 10;

/// `found` for a person or an agent to read: what each takes when they are
/// few, else one line each. `how` says how to narrow it, `all` is what there
/// is to find.
pub fn list(found: &[&CommandSpec], all: &[CommandSpec], how: &str) -> String {
    let lines = |f: fn(&CommandSpec) -> String| {
        let lines: Vec<String> = found.iter().map(|c| f(c)).collect();
        lines.join("\n")
    };
    match found.len() {
        0 => {
            let mut families: Vec<&str> =
                all.iter().filter_map(|c| c.id.split('.').next()).collect();
            families.sort_unstable();
            families.dedup();
            format!(
                "No command matches. Try one word, or a family: {}.",
                families.join(", ")
            )
        }
        n if n <= DESCRIBED => lines(describe),
        n => format!(
            "{n} commands. To see a command's params, narrow to {DESCRIBED} or fewer with {how}.\n{}",
            lines(command_line)
        ),
    }
}

/// The command `query` names, else those with every word of it in their id or
/// description, else (`wifi`) in those or their params.
pub fn search<'a>(commands: &'a [CommandSpec], query: &str) -> Vec<&'a CommandSpec> {
    if let Some(named) = commands.iter().find(|c| c.id == query.trim()) {
        return vec![named];
    }
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let with = |text: fn(&CommandSpec) -> String| -> Vec<&CommandSpec> {
        commands
            .iter()
            .filter(|c| {
                let text = text(c).to_lowercase();
                words.iter().all(|w| text.contains(w))
            })
            .collect()
    };
    let found = with(command_line);
    if found.is_empty() {
        with(describe)
    } else {
        found
    }
}

/// Up to three commands `id` may have meant: those sharing the most of its
/// words (`app.start` → `device.start`), or saying them in their description
/// (`device.boot` → `device.start`, which waits until it has booted).
pub fn similar<'a>(commands: &'a [CommandSpec], id: &str) -> Vec<&'a str> {
    let split = |s: &str| -> Vec<String> {
        s.split(['.', '_', '-', ' '])
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let asked = split(id);
    let mut scored: Vec<(usize, &str)> = commands
        .iter()
        .filter_map(|c| {
            let words = split(&c.id);
            let label = split(&c.label);
            // The verb says more than the family.
            let n: usize = asked
                .iter()
                .enumerate()
                .map(|(i, w)| match i {
                    _ if words.contains(w) => 1 + usize::from(i > 0),
                    0 => 0,
                    _ => usize::from(label.iter().any(|l| l.starts_with(w.as_str()))),
                })
                .sum();
            (n > 0).then_some((n, c.id.as_str()))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    scored.into_iter().take(3).map(|(_, id)| id).collect()
}

/// Only `fields` of `v`, each a name or a dotted path (`status.state`). A list
/// gives the fields of each of its entries, at any level. A field nothing has
/// is `null`, so a typo shows. A plain value has no fields and stays.
pub fn fields<S: AsRef<str>>(v: &Value, fields: &[S]) -> Value {
    match v {
        Value::Array(items) => return items.iter().map(|i| self::fields(i, fields)).collect(),
        Value::Object(_) => {}
        plain => return plain.clone(),
    }
    // Paths by their first segment, in the order they were given.
    let mut heads: Vec<(&str, Vec<&str>)> = Vec::new();
    for f in fields {
        let (head, rest) = match f.as_ref().split_once('.') {
            Some((h, r)) => (h, Some(r)),
            None => (f.as_ref(), None),
        };
        match heads.iter_mut().find(|(h, _)| *h == head) {
            Some((_, rests)) => rests.extend(rest),
            None => heads.push((head, rest.into_iter().collect())),
        }
    }
    let mut out = Map::new();
    for (head, rests) in heads {
        let found = v.get(head).unwrap_or(&Value::Null);
        let value = if rests.is_empty() {
            found.clone()
        } else {
            self::fields(found, &rests)
        };
        out.insert(head.to_owned(), value);
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use jidr_core::provider::NoParams;
    use serde_json::json;

    use super::*;

    fn commands() -> Vec<CommandSpec> {
        let mut start =
            CommandSpec::new::<NoParams>("device.start", "Start a device and wait for boot");
        start.long_running = true;
        vec![
            start,
            CommandSpec::new::<NoParams>("device.delete", "Delete a device").destructive(),
            CommandSpec::new::<NoParams>("gps.route_start", "Replay a route"),
            CommandSpec::new::<NoParams>("clipboard.set", "Set the clipboard"),
        ]
    }

    #[test]
    fn a_command_is_one_line_with_its_flags() {
        let c = commands();
        assert_eq!(
            command_line(&c[0]),
            "device.start: Start a device and wait for boot [job]"
        );
        assert_eq!(
            command_line(&c[1]),
            "device.delete: Delete a device [destructive]"
        );
        assert_eq!(command_line(&c[3]), "clipboard.set: Set the clipboard");
    }

    /// Every schema shape the commands use.
    #[test]
    fn a_description_says_what_the_schema_says() {
        let mut c = CommandSpec::new::<NoParams>("app.demo", "Demo");
        c.paths.insert("apk".into(), PathDir::In);
        c.params = json!({
            "$defs": {
                "Mode": { "type": "string", "enum": ["none", "adb"] },
                "Speed": { "oneOf": [
                    { "const": "slow", "description": "2G", "type": "string" },
                    { "const": "fast", "type": "string" },
                ] },
                "Point": { "type": "object", "required": ["lat"], "properties": {
                    "lat": { "type": "number" }, "alt": { "type": ["number", "null"] },
                } },
            },
            "type": "object",
            "required": ["device", "apk"],
            "properties": {
                "device": { "type": "string", "description": "Device name\nor id." },
                "apk": { "type": "string" },
                "mode": { "anyOf": [{ "$ref": "#/$defs/Mode" }, { "type": "null" }], "default": null },
                "speed": { "$ref": "#/$defs/Speed" },
                "points": { "type": "array", "items": { "$ref": "#/$defs/Point" } },
                "loop": { "type": "boolean", "default": false },
                "extra": true,
            },
        });
        assert_eq!(
            describe(&c),
            "app.demo: Demo
  device string: Device name or id.
  apk string (a file it reads)
  mode? none|adb
  speed? slow|fast
  points? [{lat: number, alt?: number}]
  loop? boolean = false
  extra? any"
        );
        let none = CommandSpec::new::<NoParams>("cache.clear", "Clear the cache");
        assert_eq!(describe(&none), "cache.clear: Clear the cache\n  no params");
    }

    #[test]
    fn every_word_of_a_search_must_match() {
        let c = commands();
        let ids = |q| {
            search(&c, q)
                .iter()
                .map(|c| c.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("Start"), ["device.start", "gps.route_start"]);
        assert_eq!(ids("start boot"), ["device.start"]);
        // "hibernate: device.start resumes it" has the words too.
        let mut named = c.clone();
        named.push(CommandSpec::new::<NoParams>("x.y", "See device.start"));
        assert_eq!(search(&named, " device.start").len(), 1);
        assert_eq!(ids("bluetooth"), Vec::<String>::new());
        let mut c = c.clone();
        c[3].params = json!({ "properties": { "wifi": { "type": "boolean" } } });
        assert_eq!(search(&c, "WIFI")[0].id, "clipboard.set", "by a param");
    }

    #[test]
    fn few_commands_are_described_and_many_listed() {
        let all = commands();
        let text = list(&search(&all, "clipboard"), &all, "words");
        assert_eq!(text, "clipboard.set: Set the clipboard\n  no params");
        let text = list(&search(&all, "bluetooth"), &all, "words");
        assert!(text.ends_with("family: clipboard, device, gps."), "{text}");
        let many: Vec<&CommandSpec> = all.iter().cycle().take(DESCRIBED + 1).collect();
        let text = list(&many, &all, "words");
        assert!(text.starts_with("11 commands. "), "{text}");
        assert_eq!(text.lines().count(), 12, "{text}");
    }

    #[test]
    fn a_wrong_id_suggests_close_ones() {
        let c = commands();
        assert_eq!(
            similar(&c, "emulator.start"),
            ["device.start", "gps.route_start"]
        );
        assert_eq!(similar(&c, "device.start_now")[0], "device.start");
        let mut c = c.clone();
        c[0].label = "Start a device and wait until it has booted".into();
        c.push(CommandSpec::new::<NoParams>("simulator.boot", "Boot one"));
        assert_eq!(
            similar(&c, "device.boot"),
            ["device.start", "simulator.boot", "device.delete"]
        );
        assert!(similar(&c, "nothing").is_empty());
    }

    #[test]
    fn fields_keep_only_what_was_asked_for() {
        let list = json!([
            { "name": "A", "status": { "state": "running", "reason": null }, "image": { "api": 35 } },
            { "name": "B", "status": { "state": "stopped" } },
        ]);
        assert_eq!(
            fields(&list, &["name", "status.state", "image.api"]),
            json!([
                { "name": "A", "status": { "state": "running" }, "image": { "api": 35 } },
                { "name": "B", "status": { "state": "stopped" }, "image": null },
            ])
        );
        // Lists inside an object, and two fields of one parent.
        let v = json!({ "used_mb": 5, "devices": [{ "id": 1, "name": "A", "mb": 2 }] });
        assert_eq!(
            fields(&v, &["devices.id", "devices.mb"]),
            json!({ "devices": [{ "id": 1, "mb": 2 }] })
        );
        assert_eq!(fields(&v, &["nope"]), json!({ "nope": null }));
        assert_eq!(fields(&json!("text"), &["nope"]), json!("text"));
    }
}
