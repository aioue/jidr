//! Keeps CI's choice of emulator tests right. For a change in the crates of
//! [`APPS`] alone, `scripts/ci-emulator-matrix.sh` runs only the emulator
//! tests of those crates. That is safe while nothing else depends on them and
//! their tests are all in its `APPS` list.

/// The crates, by folder, that `.github/workflows/ci.yml` leaves out of its
/// `shared` filter.
const APPS: &[&str] = &[
    "apps/jidr",
    "apps/jidr-gui",
    "crates/jidr-mcp",
    "crates/jidr-ui",
];

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::Value;

    use super::*;

    fn metadata() -> Value {
        let out = std::process::Command::new(crate::cargo())
            .args(["metadata", "--format-version", "1", "--locked", "--no-deps"])
            .current_dir(crate::workspace_root())
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn folder(package: &Value) -> String {
        let manifest = Path::new(package["manifest_path"].as_str().unwrap());
        manifest
            .parent()
            .unwrap()
            .strip_prefix(crate::workspace_root())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    }

    #[test]
    fn nothing_else_depends_on_the_apps() {
        let meta = metadata();
        let packages = meta["packages"].as_array().unwrap();
        let is_app = |p: &Value| APPS.contains(&folder(p).as_str());
        let apps: Vec<&str> = packages
            .iter()
            .filter(|p| is_app(p))
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(apps.len(), APPS.len(), "{apps:?}");
        for p in packages.iter().filter(|p| !is_app(p)) {
            for d in p["dependencies"].as_array().unwrap() {
                let d = d["name"].as_str().unwrap();
                assert!(
                    !apps.contains(&d),
                    "{} depends on {d}: take it out of APPS here and in ci.yml's `shared` filter",
                    p["name"]
                );
            }
        }
        let ci = std::fs::read_to_string(crate::workspace_root().join(".github/workflows/ci.yml"))
            .unwrap();
        for app in APPS {
            assert!(ci.contains(&format!("- '!{app}/**'")), "ci.yml: {app}");
        }
    }

    #[test]
    fn the_apps_shard_has_all_their_emulator_tests() {
        let script =
            std::fs::read_to_string(crate::workspace_root().join("scripts/ci-emulator-matrix.sh"))
                .unwrap();
        let apps = script.lines().find(|l| l.starts_with("APPS=")).unwrap();
        for app in APPS {
            let Ok(tests) = std::fs::read_dir(crate::workspace_root().join(app).join("tests"))
            else {
                continue;
            };
            for f in tests {
                let path = f.unwrap().path();
                let name = path.file_stem().unwrap().to_string_lossy().into_owned();
                let emulator = std::fs::read_to_string(&path)
                    .is_ok_and(|t| t.contains("feature = \"emulator\""));
                assert!(
                    !emulator || apps.contains(&name),
                    "{app}: add {name} to APPS"
                );
            }
        }
    }
}
