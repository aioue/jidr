//! `jidr skill` (D43): what an agent needs to know, from the binary itself.
//!
//! `skills/` is compiled in, so `jidr skill` always describes the commands this
//! `jidr` has. `jidr skill --out <dir>` writes one short skill there that says
//! when to use Jidr and to run `jidr skill`, which names the other guides.
//! Agents load every installed skill's description in every session, so one
//! short one costs them less than four, and an upgrade can't leave an old copy
//! behind.

use std::path::{Path, PathBuf};

use clap::ValueEnum;
use jidr_core::{ErrorCode, JidrError, JidrResult, ResultExt};

use crate::cli::Guide;

/// The `SKILL.md` that `--out` writes. Not in `skills/`, whose files are the
/// guides.
const STUB: &str = include_str!("skill_stub.md");

/// Its folder, and the name agents know it by.
const NAME: &str = "jidr";

/// Ends a written skill and marks it as Jidr's, so writing or removing one
/// never touches a skill someone else put there, such as a copy from
/// `npx skills add`.
const MARK: &str = "<!-- Written by `jidr skill --out`. -->";

/// `jidr skill [guide]`: the basics, or a further guide, without the
/// frontmatter that only a skill file needs.
pub fn text(guide: Option<Guide>) -> &'static str {
    let text = match guide {
        None => include_str!("../../../skills/jidr/SKILL.md"),
        Some(Guide::AppTesting) => include_str!("../../../skills/jidr-app-testing/SKILL.md"),
        Some(Guide::AgentDevices) => include_str!("../../../skills/jidr-agent-devices/SKILL.md"),
        Some(Guide::Root) => include_str!("../../../skills/jidr-root/SKILL.md"),
        Some(Guide::Ios) => include_str!("../../../skills/jidr/references/ios.md"),
        Some(Guide::Phones) => include_str!("../../../skills/jidr/references/phones.md"),
        Some(Guide::Remote) => include_str!("../../../skills/jidr/references/remote.md"),
        Some(Guide::Setup) => include_str!("../../../skills/jidr/references/install.md"),
    };
    without_frontmatter(text)
}

/// What `jidr skill <guide>` takes, for its JSON.
pub fn name(guide: Guide) -> String {
    guide
        .to_possible_value()
        .map(|v| v.get_name().to_owned())
        .unwrap_or_default()
}

fn without_frontmatter(text: &str) -> &str {
    text.strip_prefix("---\n")
        .and_then(|t| t.split_once("\n---\n"))
        .map_or(text, |(_, body)| body.trim_start())
}

/// Whether `dir` holds a skill [`write`] wrote. A link is never one: it leads
/// to a copy kept somewhere else.
fn is_ours(dir: &Path) -> bool {
    !dir.is_symlink()
        && std::fs::read_to_string(dir.join("SKILL.md")).is_ok_and(|t| t.contains(MARK))
}

/// `jidr skill --out <folder>`: writes `<folder>/jidr/SKILL.md` and returns its
/// path. Again is an update.
pub fn write(folder: &Path) -> JidrResult<PathBuf> {
    let dir = folder.join(NAME);
    if (dir.exists() || dir.is_symlink()) && !is_ours(&dir) {
        return Err(JidrError::usage(format!(
            "{} is there already and `jidr skill` didn't write it; delete it to get this one",
            dir.display()
        )));
    }
    let file = dir.join("SKILL.md");
    let write = || {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(&file, format!("{STUB}\n{MARK}\n"))
    };
    write().ctx(ErrorCode::Unexpected, format!("writing {}", file.display()))?;
    Ok(file)
}

/// The folders agents read a user's own skills from: the shared
/// `~/.agents/skills` (Codex, Cursor and others), and Claude Code's. `claude`
/// is `CLAUDE_CONFIG_DIR`.
pub fn user_folders(home: &Path, claude: Option<PathBuf>) -> [PathBuf; 2] {
    let claude = claude.unwrap_or_else(|| home.join(".claude"));
    [home.join(".agents/skills"), claude.join("skills")]
}

/// `jidr uninstall`: deletes the skill from each of `folders` if [`write`]
/// wrote it. Returns the folders removed.
pub fn remove(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for folder in folders {
        let dir = folder.join(NAME);
        // The file, then its folder if that leaves it empty.
        if is_ours(&dir) && std::fs::remove_file(dir.join("SKILL.md")).is_ok() {
            let _ = std::fs::remove_dir(&dir);
            removed.push(dir);
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guides() -> impl Iterator<Item = Option<Guide>> {
        std::iter::once(None).chain(Guide::value_variants().iter().copied().map(Some))
    }

    /// A new skill or reference must be added to [`Guide`], or `jidr skill`
    /// wouldn't have it.
    #[test]
    fn every_file_in_skills_is_a_guide() {
        let mut dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills")];
        let mut files = 0;
        while let Some(dir) = dirs.pop() {
            for f in std::fs::read_dir(dir).unwrap() {
                let path = f.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "md") {
                    let on_disk = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        guides().any(|g| text(g) == without_frontmatter(&on_disk)),
                        "{} is not a guide",
                        path.display()
                    );
                    files += 1;
                }
            }
        }
        assert_eq!(files, guides().count());
    }

    /// Only the basics are in the written skill, so they must lead to every
    /// other guide.
    #[test]
    fn the_basics_name_every_other_guide() {
        for g in guides() {
            assert!(text(g).starts_with("# "), "{g:?}: {:.60}", text(g));
            if let Some(g) = g {
                let command = format!("`jidr skill {}`", name(g));
                assert!(
                    text(None).contains(&command),
                    "{command} is never mentioned"
                );
            }
        }
    }

    #[test]
    fn the_skill_is_written_updated_and_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = user_folders(tmp.path(), None);
        assert_eq!(folders[1], tmp.path().join(".claude/skills"));
        let file = write(&folders[1]).unwrap();
        assert_eq!(file, folders[1].join("jidr/SKILL.md"));
        let skill = std::fs::read_to_string(&file).unwrap();
        assert!(
            skill.starts_with("---\nname: jidr\ndescription: "),
            "{skill}"
        );
        assert!(skill.contains("\njidr skill\n"), "{skill}");
        // The part that every session of every agent pays for.
        let front = skill.len() - without_frontmatter(&skill).len();
        assert!(front < 500, "{front} bytes");
        assert_eq!(write(&folders[1]).unwrap(), file, "again: an update");
        assert_eq!(remove(&folders), [folders[1].join("jidr")]);
        assert!(!folders[1].join("jidr").exists());
        assert_eq!(remove(&folders), Vec::<PathBuf>::new());
    }

    /// A copy from `npx skills add`, and a link to one.
    #[test]
    fn a_skill_from_elsewhere_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = [tmp.path().join("agents"), tmp.path().join("claude")];
        let own = folders[0].join("jidr");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("SKILL.md"), "mine").unwrap();
        assert_eq!(write(&folders[0]).unwrap_err().code, ErrorCode::Usage);
        #[cfg(unix)]
        {
            std::fs::create_dir_all(&folders[1]).unwrap();
            std::os::unix::fs::symlink(&own, folders[1].join("jidr")).unwrap();
            assert_eq!(write(&folders[1]).unwrap_err().code, ErrorCode::Usage);
        }
        assert_eq!(remove(&folders), Vec::<PathBuf>::new());
        assert_eq!(
            std::fs::read_to_string(own.join("SKILL.md")).unwrap(),
            "mine"
        );
    }
}
