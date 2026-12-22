//! Paths as people read them.

use std::path::Path;

/// The longest path (in UTF-16 units) Windows opens in the ordinary form:
/// `MAX_PATH` without its final NUL.
const MAX_ORDINARY: usize = 259;

/// `path` for a message or a table: a Windows verbatim path, as
/// `canonicalize` returns it, in its ordinary form (`\\?\C:\x` → `C:\x`,
/// `\\?\UNC\server\share` → `\\server\share`; #175). A path whose ordinary
/// form would mean something else or not open (a volume id, a name such as
/// `aux` or `a.`, more than 259 characters) and every other path stay as
/// they are.
///
/// Works on the text, so a Windows host's path reads the same on any client.
/// Only for people: open, compare, send and print as JSON the path itself.
pub fn display_path(path: impl AsRef<Path>) -> String {
    let text = path.as_ref().to_string_lossy();
    ordinary(&text).unwrap_or_else(|| text.into_owned())
}

/// The ordinary form of a verbatim path, if it has one that means the same.
fn ordinary(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    let (short, names) = match rest.split_at_checked(4) {
        Some((unc, share)) if unc.eq_ignore_ascii_case(r"UNC\") => {
            // A server alone is no path.
            share.split_once('\\').filter(|(_, s)| !s.is_empty())?;
            (format!(r"\\{share}"), share)
        }
        _ => {
            let (drive, names) = rest.split_once('\\')?;
            let letter = drive.strip_suffix(':')?;
            if letter.len() != 1 || !letter.starts_with(|c: char| c.is_ascii_alphabetic()) {
                return None;
            }
            (rest.to_owned(), names)
        }
    };
    let names = names.strip_suffix('\\').unwrap_or(names);
    let same = names.is_empty() || names.split('\\').all(is_plain_name);
    (same && short.encode_utf16().count() <= MAX_ORDINARY).then_some(short)
}

/// Whether Windows takes `name` as it is in an ordinary path. It drops
/// trailing dots and spaces, resolves `.` and `..`, reads `/` as a separator
/// and opens a device for names such as `NUL` or `com1.txt`.
fn is_plain_name(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.contains(|c: char| c < ' ' || r#"<>:"/|?*"#.contains(c))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let stem = stem.to_ascii_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            let mut n = n.chars();
            matches!(n.next(), Some('0'..='9' | '¹' | '²' | '³')) && n.next().is_none()
        });
    !numbered
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_drive_paths_lose_the_prefix() {
        for (path, shown) in [
            (r"\\?\C:\Users\me\site", r"C:\Users\me\site"),
            (r"\\?\d:\My Site\a.b.txt", r"d:\My Site\a.b.txt"),
            (r"\\?\C:\موقع\é", r"C:\موقع\é"),
            (r"\\?\C:\site\", r"C:\site\"),
            (r"\\?\C:\", r"C:\"),
            (
                r"\\?\C:\console\com10\auxiliary",
                r"C:\console\com10\auxiliary",
            ),
        ] {
            assert_eq!(display_path(path), shown);
        }
    }

    #[test]
    fn verbatim_unc_paths_keep_their_two_backslashes() {
        for (path, shown) in [
            (r"\\?\UNC\server\share", r"\\server\share"),
            (r"\\?\UNC\server\share\a b\c", r"\\server\share\a b\c"),
            (r"\\?\unc\server\c$\x", r"\\server\c$\x"),
        ] {
            assert_eq!(display_path(path), shown);
        }
    }

    #[test]
    fn paths_that_would_mean_something_else_stay() {
        for path in [
            r"\\?\Volume{b75e2c83-0000-0000-0000-602f00000000}\x",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\x",
            r"\\?\UNC\server",
            r"\\?\UNC\server\",
            r"\\?\UNC\\share",
            r"\\?\C:",
            r"\\?\C:x",
            r"\\?\CC:\x",
            r"\\?\",
            r"\\?\é:\x",
            r"\\?\C:\a.",
            r"\\?\C:\a \b",
            r"\\?\C:\a\..\b",
            r"\\?\C:\a\\b",
            r"\\?\C:\a/b",
            r"\\?\C:\a:b",
            r"\\?\C:\aux",
            r"\\?\C:\x\Nul.txt",
            r"\\?\C:\x\com1 .log",
            r"\\?\UNC\server\share\LPT¹",
        ] {
            assert_eq!(display_path(path), path);
        }
    }

    #[test]
    fn long_paths_stay() {
        let ordinary = format!(r"C:\{}", "é".repeat(MAX_ORDINARY - 3));
        assert_eq!(display_path(format!(r"\\?\{ordinary}")), ordinary);
        let long = format!(r"\\?\{ordinary}é");
        assert_eq!(display_path(&long), long);
    }

    #[test]
    fn other_paths_stay() {
        for path in [
            "/Users/me/site",
            "site",
            "",
            r"C:\Users\me",
            r"\\server\share\x",
            r"\\.\pipe\jidr",
        ] {
            assert_eq!(display_path(path), path);
        }
    }

    /// Regression (#175): what `canonicalize` returns on Windows.
    #[cfg(windows)]
    #[test]
    fn a_canonical_path_reads_as_an_ordinary_one() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        assert!(canonical.to_str().unwrap().starts_with(r"\\?\"));
        let shown = display_path(&canonical);
        assert!(!shown.starts_with(r"\\"), "{shown}");
        assert_eq!(std::fs::canonicalize(&shown).unwrap(), canonical);
    }
}
