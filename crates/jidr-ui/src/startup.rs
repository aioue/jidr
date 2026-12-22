//! What the app says when it can't start (#185), and when it counts as
//! started. `jidr-gui` shows the text in a message box on Windows, where the
//! release app has no console.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use jidr_core::JidrPaths;

use crate::i18n::{self, Lang, tr};
use crate::settings::Prefs;

static STARTED: AtomicBool = AtomicBool::new(false);

/// Whether the main window exists and the event loop handles events. A
/// failure before that is a start-up failure.
pub fn started() -> bool {
    STARTED.load(Ordering::Relaxed)
}

pub(crate) fn mark_started() {
    STARTED.store(true, Ordering::Relaxed);
}

/// Switches the Rust strings to the user's language before anything that can
/// fail. Slint's own strings follow once a component exists
/// (`Ctx::apply_language`).
pub(crate) fn use_saved_language() {
    let prefs = JidrPaths::discover()
        .map(|p| Prefs::load(&p.data))
        .unwrap_or_default();
    i18n::set(Lang::resolve(&prefs.language));
}

/// The message box's title.
pub fn failure_title() -> String {
    tr!("Jidr")
}

/// The message box's text. `log` is the file the failure was written to, or
/// `None` when it couldn't be written. English when the failure came before
/// the language was known.
pub fn failure_text(error: &str, log: Option<&Path>) -> String {
    let what = tr!("Jidr couldn't start: {}", error);
    let details = match log {
        Some(path) => tr!("The details are in {}", path.display()),
        None => tr!("The details couldn't be saved to a log file."),
    };
    format!("{what}\n\n{details}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_text_names_the_error_and_the_log() {
        i18n::set(Lang::En);
        let log = Path::new("logs").join("gui-startup.log");
        assert_eq!(
            failure_text("no display", Some(&log)),
            format!(
                "Jidr couldn't start: no display\n\nThe details are in {}",
                log.display()
            )
        );
        assert_eq!(
            failure_text("no display", None),
            "Jidr couldn't start: no display\n\nThe details couldn't be saved to a log file."
        );
    }

    #[test]
    fn failure_text_is_translated_and_keeps_the_error_and_the_path() {
        let log = Path::new("logs").join("gui-startup.log");
        i18n::set(Lang::En);
        let english = failure_text("no display", Some(&log));
        for lang in Lang::ALL.into_iter().filter(|l| *l != Lang::En) {
            i18n::set(lang);
            let text = failure_text("no display", Some(&log));
            assert_ne!(text, english, "{lang:?}");
            assert!(text.contains("no display"), "{lang:?}: {text}");
            assert!(
                text.contains(&log.display().to_string()),
                "{lang:?}: {text}"
            );
        }
        i18n::set(Lang::En);
    }
}
