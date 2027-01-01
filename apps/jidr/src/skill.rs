//! `jidr skill` (D43): the agent skills, from the binary itself.
//!
//! `skills/` is compiled in, so `jidr skill get` always describes the commands
//! this `jidr` has. `jidr skill install` gives agents a stub per skill that
//! says when to use it and to run `jidr skill get`: an agent reads the rest
//! only when it needs it, and an upgrade can't leave an old copy behind.

use std::path::{Path, PathBuf};

use jidr_core::{ErrorCode, JidrError, JidrResult, ResultExt};
use serde::Serialize;

/// A skill: its folder in `skills/` and its files, `SKILL.md` first.
struct Skill {
    name: &'static str,
    files: &'static [(&'static str, &'static str)],
}

macro_rules! skill {
    ($name:literal: $($file:literal),+) => {
        Skill {
            name: $name,
            files: &[$((
                $file,
                include_str!(concat!("../../../skills/", $name, "/", $file)),
            )),+],
        }
    };
}

const SKILLS: &[Skill] = &[
    skill!("jidr": "SKILL.md", "references/ios.md", "references/phones.md", "references/remote.md", "references/install.md"),
    skill!("jidr-app-testing": "SKILL.md"),
    skill!("jidr-agent-devices": "SKILL.md"),
    skill!("jidr-root": "SKILL.md"),
];

/// Marks a stub as Jidr's, so an install or removal never touches a skill
/// someone else put there, such as a copy from `npx skills add`.
const MARK: &str = "<!-- Written by `jidr skill install`. -->";

fn find(name: &str) -> JidrResult<&'static Skill> {
    SKILLS.iter().find(|s| s.name == name).ok_or_else(|| {
        let names: Vec<&str> = SKILLS.iter().map(|s| s.name).collect();
        JidrError::not_found(format!("no skill {name}; there are {}", names.join(", ")))
    })
}

/// `SKILL.md` split into its frontmatter, without the `---` lines, and its
/// body.
fn split(text: &str) -> (&str, &str) {
    text.strip_prefix("---\n")
        .and_then(|t| t.split_once("\n---\n"))
        .map_or(("", text), |(front, body)| (front, body.trim_start()))
}

impl Skill {
    fn text(&self) -> &'static str {
        self.files.first().map_or("", |f| f.1)
    }

    fn description(&self) -> String {
        let (front, _) = split(self.text());
        front
            .lines()
            .find_map(|l| l.strip_prefix("description:"))
            .map(|d| d.trim().trim_matches('"').replace("\\\"", "\""))
            .unwrap_or_default()
    }

    /// The installed `SKILL.md`: the same frontmatter, which is what an agent
    /// decides by, and where the rest is.
    fn stub(&self) -> String {
        let (front, _) = split(self.text());
        let name = self.name;
        format!(
            "---\n{front}\n---\n\n{MARK}\n\nRun `jidr skill get {name}` and follow what it prints. It comes with the installed `jidr`, so it matches its commands.\n\nIf `jidr` isn't on the `PATH`, ask the user to install Jidr (https://jidr.ly) or, on a Mac, use `/Applications/Jidr.app/Contents/Helpers/jidr`.\n"
        )
    }
}

#[derive(Debug, Serialize)]
pub struct Listed {
    pub name: &'static str,
    pub description: String,
    /// Further files, for `jidr skill get <name> <file>`.
    pub files: Vec<&'static str>,
}

/// `jidr skill list`.
pub fn list() -> Vec<Listed> {
    SKILLS
        .iter()
        .map(|s| Listed {
            name: s.name,
            description: s.description(),
            files: s.files.iter().skip(1).map(|f| f.0).collect(),
        })
        .collect()
}

/// `jidr skill list` as text: what each is for, up to its first full stop.
pub fn list_text(skills: &[Listed]) -> String {
    let mut out = String::from("Print one with `jidr skill get <name>`.");
    for s in skills {
        let first = s.description.split_inclusive(". ").next().unwrap_or("");
        out.push_str(&format!("\n{}: {}", s.name, first.trim_end()));
    }
    out
}

/// `jidr skill get <name> [file]`: the skill's text, without its frontmatter,
/// or one of its further files.
pub fn get(name: &str, file: Option<&str>) -> JidrResult<&'static str> {
    let skill = find(name)?;
    let Some(file) = file else {
        return Ok(split(skill.text()).1);
    };
    skill
        .files
        .iter()
        .find(|f| f.0 == file)
        .map(|f| f.1)
        .ok_or_else(|| {
            let files: Vec<&str> = skill.files.iter().skip(1).map(|f| f.0).collect();
            JidrError::not_found(if files.is_empty() {
                format!("skill {name} has no further files")
            } else {
                format!("skill {name} has no {file}; it has {}", files.join(", "))
            })
        })
}

/// The folders agents read skills from: the shared `~/.agents/skills` (Codex,
/// Cursor and others), and Claude Code's own, when it has been used here.
/// `claude` is `CLAUDE_CONFIG_DIR`.
pub fn folders(home: &Path, claude: Option<PathBuf>) -> Vec<PathBuf> {
    let claude = claude.unwrap_or_else(|| home.join(".claude"));
    let mut v = vec![home.join(".agents/skills")];
    if claude.is_dir() {
        v.push(claude.join("skills"));
    }
    v
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Installed {
    pub installed: Vec<PathBuf>,
    /// Left as they were: someone else's skill of the same name.
    pub skipped: Vec<PathBuf>,
}

/// Whether `dir` holds a stub [`install`] wrote. A link is never one: it
/// leads to a copy kept somewhere else.
fn is_ours(dir: &Path) -> bool {
    !dir.is_symlink()
        && std::fs::read_to_string(dir.join("SKILL.md")).is_ok_and(|t| t.contains(MARK))
}

/// `jidr skill install`: a stub of every skill in each of `folders`.
pub fn install(folders: &[PathBuf]) -> JidrResult<Installed> {
    let mut out = Installed::default();
    for folder in folders {
        for s in SKILLS {
            let dir = folder.join(s.name);
            if (dir.exists() || dir.is_symlink()) && !is_ours(&dir) {
                out.skipped.push(dir);
                continue;
            }
            let write = || {
                std::fs::create_dir_all(&dir)?;
                std::fs::write(dir.join("SKILL.md"), s.stub())
            };
            write().ctx(ErrorCode::Unexpected, format!("writing {}", dir.display()))?;
            out.installed.push(dir);
        }
    }
    Ok(out)
}

/// `jidr skill remove` and `jidr uninstall`: deletes the stubs, and nothing
/// else. Returns the folders removed.
pub fn remove(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for folder in folders {
        for s in SKILLS {
            let dir = folder.join(s.name);
            // The file, then its folder if that leaves it empty.
            if is_ours(&dir) && std::fs::remove_file(dir.join("SKILL.md")).is_ok() {
                let _ = std::fs::remove_dir(&dir);
                removed.push(dir);
            }
        }
    }
    removed
}

/// `jidr skill install` as text.
pub fn install_text(r: &Installed) -> String {
    let mut lines: Vec<String> = Vec::new();
    for dir in &r.installed {
        lines.push(format!("Installed {}", dir.display()));
    }
    for dir in &r.skipped {
        lines.push(format!(
            "Skipped {}: it wasn't installed by `jidr skill install`; delete it to get this one",
            dir.display()
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new skill or reference must be added to `SKILLS`, or `jidr skill`
    /// wouldn't have it.
    #[test]
    fn every_file_in_skills_is_built_in() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
        let mut on_disk = Vec::new();
        for skill in std::fs::read_dir(&root).unwrap() {
            let skill = skill.unwrap();
            if !skill.file_type().unwrap().is_dir() {
                continue;
            }
            let mut dirs = vec![skill.path()];
            while let Some(dir) = dirs.pop() {
                for f in std::fs::read_dir(dir).unwrap() {
                    let path = f.unwrap().path();
                    if path.is_dir() {
                        dirs.push(path);
                    } else if path.extension().is_some_and(|e| e == "md") {
                        let rel = path.strip_prefix(&root).unwrap();
                        on_disk.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
        on_disk.sort();
        let mut built_in: Vec<String> = SKILLS
            .iter()
            .flat_map(|s| s.files.iter().map(|f| format!("{}/{}", s.name, f.0)))
            .collect();
        built_in.sort();
        assert_eq!(built_in, on_disk);
    }

    #[test]
    fn a_skill_is_printed_without_its_frontmatter() {
        for s in list() {
            let text = get(s.name, None).unwrap();
            assert!(text.starts_with("# "), "{}: {text:.60}", s.name);
            assert!(!s.description.is_empty() && !s.description.starts_with('"'));
            for file in s.files {
                // Otherwise an agent wouldn't know it is there.
                assert!(
                    text.contains(&format!("jidr skill get {} {file}", s.name)),
                    "{}: {file} is never mentioned",
                    s.name
                );
                assert!(get(s.name, Some(file)).unwrap().starts_with("# "));
            }
        }
        let e = get("nope", None).unwrap_err();
        assert!(e.message.contains("jidr-app-testing"), "{e}");
        assert!(get("jidr", Some("nope.md")).is_err());
        assert!(get("jidr-root", Some("nope.md")).is_err());
    }

    #[test]
    fn stubs_are_installed_updated_and_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        assert_eq!(folders(home, None), [home.join(".agents/skills")]);
        std::fs::create_dir(home.join(".claude")).unwrap();
        let folders = folders(home, None);
        assert_eq!(folders[1], home.join(".claude/skills"));

        // A copy from `npx skills add`, and a link to one.
        let own = folders[0].join("jidr-root");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("SKILL.md"), "mine").unwrap();
        #[cfg(unix)]
        {
            std::fs::create_dir_all(&folders[1]).unwrap();
            std::os::unix::fs::symlink(&own, folders[1].join("jidr-root")).unwrap();
        }

        let first = install(&folders).unwrap();
        assert!(first.skipped.contains(&own), "{first:?}");
        #[cfg(unix)]
        assert_eq!((first.installed.len(), first.skipped.len()), (6, 2));
        let stub = std::fs::read_to_string(folders[1].join("jidr/SKILL.md")).unwrap();
        assert!(stub.starts_with("---\nname: jidr\ndescription: "), "{stub}");
        assert!(stub.contains("`jidr skill get jidr`"), "{stub}");
        assert!(stub.len() < 1800, "{} bytes", stub.len());
        assert_eq!(install(&folders).unwrap(), first, "again: an update");

        let removed = remove(&folders);
        assert_eq!(removed, first.installed);
        assert!(!folders[1].join("jidr").exists());
        assert_eq!(
            std::fs::read_to_string(own.join("SKILL.md")).unwrap(),
            "mine"
        );
        assert_eq!(remove(&folders), Vec::<PathBuf>::new());
    }
}
