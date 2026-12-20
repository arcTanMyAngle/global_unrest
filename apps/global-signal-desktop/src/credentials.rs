//! "Set up keys" — paste the few logins/keys some feeds need, from inside the
//! app, instead of hand-editing a `.env` file.
//!
//! Saved keys go to `credentials.env` in the app's local data directory
//! (`%LOCALAPPDATA%\LiveEarthSignals\...` on Windows), which is outside the
//! repository and readable only by this user profile. It is loaded at
//! startup *after* the process environment, `.env`, and `.env.local`, so
//! anything already set there wins (CLAUDE.md product rule 5: credentials
//! stay in the environment or local, uncommitted files).
//!
//! Secrecy rules this module keeps:
//! - A saved value is never drawn again, in any form: no echo, no masked
//!   prefix, no length. The screen shows only "set" / "not set".
//! - Nothing here logs a value. Errors name the file path and the I/O error.
//! - Only the variables in [`KEYS`] can be written, so this cannot become a
//!   general environment editor.
//!
//! Sources read their credentials when the app starts, so a saved key takes
//! effect on the next launch; the screen says so rather than pretending.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use egui::{Color32, RichText, Ui};

const TEXT_DIM: Color32 = Color32::from_rgb(148, 155, 168);
const TEXT_LEAD: Color32 = Color32::from_rgb(216, 221, 231);
const OK: Color32 = Color32::from_rgb(126, 200, 140);
const WARN: Color32 = Color32::from_rgb(255, 196, 110);

/// One variable a person may set from the app.
pub struct KeyField {
    pub var: &'static str,
    /// Plain-language name shown beside the box.
    pub label: &'static str,
    /// Mask what is typed. Everything except an email address.
    pub secret: bool,
}

/// One feed's worth of keys, with what it unlocks and where to get them.
pub struct KeyGroup {
    pub title: &'static str,
    pub unlocks: &'static str,
    pub get_it: &'static str,
    pub get_it_url: &'static str,
    pub fields: &'static [KeyField],
}

/// Every variable this screen can write. Telegram is deliberately absent:
/// it needs a one-time interactive sign-in from a terminal, which a text box
/// cannot do (README "Telegram").
pub const KEYS: &[KeyGroup] = &[
    KeyGroup {
        title: "UCDP",
        unlocks: "Researcher-checked conflict events, refreshed daily.",
        get_it: "Request a free personal access token",
        get_it_url: "https://ucdp.uu.se/apidocs/",
        fields: &[KeyField {
            var: "UCDP_ACCESS_TOKEN",
            label: "Access token",
            secret: true,
        }],
    },
    KeyGroup {
        title: "Google Gemini",
        unlocks: "The Daily Events page's written summary of a chosen day.",
        get_it: "Create an API key in Google AI Studio",
        get_it_url: "https://aistudio.google.com/apikey",
        fields: &[KeyField {
            var: "GEMINI_API_KEY",
            label: "API key",
            secret: true,
        }],
    },
    KeyGroup {
        title: "City crime statistics (optional)",
        unlocks: "Works without a key. A free app token gives the city data \
                  portals' own request allowance instead of a shared one.",
        get_it: "Create a free Socrata app token",
        get_it_url: "https://dev.socrata.com/docs/app-tokens.html",
        fields: &[KeyField {
            var: "SOCRATA_APP_TOKEN",
            label: "App token",
            secret: true,
        }],
    },
];

fn is_known(var: &str) -> bool {
    KEYS.iter()
        .flat_map(|g| g.fields.iter())
        .any(|f| f.var == var)
}

/// Where saved keys live.
pub fn path() -> PathBuf {
    crate::app::data_dir().join("credentials.env")
}

/// Load saved keys into the process environment without overriding anything
/// already set. Called once from `main`, after `.env` / `.env.local`.
pub fn load_into_env() {
    let p = path();
    if p.exists()
        && let Err(e) = dotenvy::from_path(&p)
    {
        // The error names a line, never a value.
        tracing::warn!("could not read {}: {e}", p.display());
    }
}

/// Is this variable set anywhere (process env, `.env`, or the saved file)?
/// A yes/no only — the value never leaves this function.
pub fn is_set(var: &str) -> bool {
    std::env::var(var).is_ok_and(|v| !v.trim().is_empty())
}

/// Names saved in the app's own file (not values).
fn saved_names(file: &Path) -> Vec<String> {
    read_file(file).into_keys().collect()
}

fn read_file(file: &Path) -> BTreeMap<String, String> {
    let Ok(iter) = dotenvy::from_path_iter(file) else {
        return BTreeMap::new();
    };
    iter.filter_map(Result::ok)
        .filter(|(k, v)| is_known(k) && !v.trim().is_empty())
        .collect()
}

/// Why a pasted value cannot be saved as-is. The file uses single quotes,
/// which keep `$`, `#`, `"`, `\` and spaces literal; only a single quote or a
/// line break cannot be represented.
fn reject_reason(value: &str) -> Option<&'static str> {
    if value.contains('\'') {
        Some("contains a single quote (') — put this one in a .env file instead")
    } else if value.contains('\n') || value.contains('\r') {
        Some("contains a line break — paste it as one line")
    } else {
        None
    }
}

/// Apply `updates` (`Some` = set, `None` = remove) to the saved file and
/// write it back atomically. Unknown variable names are ignored.
pub fn save(file: &Path, updates: &[(&str, Option<String>)]) -> std::io::Result<()> {
    let mut map = read_file(file);
    for (var, value) in updates {
        if !is_known(var) {
            continue;
        }
        match value {
            Some(v) => {
                map.insert((*var).to_string(), v.trim().to_string());
            }
            None => {
                map.remove(*var);
            }
        }
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("env.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        writeln!(
            f,
            "# Live Earth Signals — keys saved from Settings → Set up keys.\n\
             # Local to this computer; never committed. Delete this file to forget them."
        )?;
        for (k, v) in &map {
            writeln!(f, "{k}='{v}'")?;
        }
        f.sync_all()?;
    }
    std::fs::rename(&tmp, file)
}

/// Text typed but not yet saved, plus the last save's outcome. Lives on
/// `App`; drafts are dropped as soon as they are saved.
#[derive(Default)]
pub struct KeyEditor {
    drafts: BTreeMap<&'static str, String>,
    notice: Option<(String, bool)>,
    /// Names saved this session — shown as "saved, takes effect after
    /// restart" because sources read keys only at startup.
    saved_this_session: Vec<&'static str>,
}

/// Draw the "Set up keys" section.
pub fn show(editor: &mut KeyEditor, ui: &mut Ui) {
    let file = path();
    let in_file = saved_names(&file);

    egui::CollapsingHeader::new(RichText::new("Set up keys").strong())
        .default_open(KEYS.iter().any(|g| g.fields.iter().any(|f| !is_set(f.var))))
        .show(ui, |ui| {
            ui.label(
                RichText::new(
                    "Most feeds work with no setup. These few need a free login or \
                     key. Paste it below and press Save — it is kept only on this \
                     computer and never shown again.",
                )
                .color(TEXT_DIM),
            );
            ui.add_space(6.0);

            for group in KEYS {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(group.title).color(TEXT_LEAD).strong());
                    ui.hyperlink_to(
                        RichText::new(format!("{} ↗", group.get_it)).small(),
                        group.get_it_url,
                    );
                });
                ui.label(RichText::new(group.unlocks).color(TEXT_DIM).small());
                for field in group.fields {
                    key_row(editor, ui, field, &in_file);
                }
                ui.add_space(6.0);
            }

            ui.horizontal(|ui| {
                let pending = editor.drafts.values().any(|v| !v.trim().is_empty());
                if ui
                    .add_enabled(pending, egui::Button::new("Save keys"))
                    .on_hover_text("Saves to this computer only")
                    .clicked()
                {
                    save_drafts(editor, &file);
                }
                ui.label(
                    RichText::new(format!("Saved to {}", file.display()))
                        .color(TEXT_DIM)
                        .small(),
                );
            });
            if let Some((msg, good)) = &editor.notice {
                ui.label(RichText::new(msg).color(if *good { OK } else { WARN }));
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Telegram needs a one-time sign-in from a terminal; see the \
                     README section \"Telegram\".",
                )
                .color(TEXT_DIM)
                .small(),
            );
        });
}

fn key_row(editor: &mut KeyEditor, ui: &mut Ui, field: &KeyField, in_file: &[String]) {
    let saved_here = in_file.iter().any(|n| n == field.var);
    let pending_restart = editor.saved_this_session.contains(&field.var);
    ui.horizontal(|ui| {
        ui.add_sized(
            [130.0, 18.0],
            egui::Label::new(RichText::new(field.label).color(TEXT_LEAD)),
        );
        let draft = editor.drafts.entry(field.var).or_default();
        ui.add(
            egui::TextEdit::singleline(draft)
                .password(field.secret)
                .hint_text(if is_set(field.var) || saved_here {
                    "set — paste to replace"
                } else {
                    "paste here"
                })
                .desired_width(240.0),
        )
        .on_hover_text(format!("Stored as {}", field.var));

        let (state, colour) = if pending_restart {
            ("saved — restart the app to use it", OK)
        } else if is_set(field.var) {
            ("set", OK)
        } else {
            ("not set", WARN)
        };
        ui.label(RichText::new(state).color(colour).small());

        if saved_here
            && ui
                .small_button("Remove")
                .on_hover_text("Forget the key saved in the app")
                .clicked()
        {
            match save(&path(), &[(field.var, None)]) {
                Ok(()) => {
                    editor.saved_this_session.retain(|v| *v != field.var);
                    editor.notice = Some((
                        format!(
                            "Removed {}. Restart the app for it to take effect.",
                            field.label
                        ),
                        true,
                    ));
                }
                Err(e) => {
                    tracing::warn!("could not update {}: {e}", path().display());
                    editor.notice = Some((format!("Could not save: {e}"), false));
                }
            }
        }
    });
}

fn save_drafts(editor: &mut KeyEditor, file: &Path) {
    let mut updates = Vec::new();
    for (var, value) in &editor.drafts {
        let v = value.trim();
        if v.is_empty() {
            continue;
        }
        if let Some(why) = reject_reason(v) {
            editor.notice = Some((format!("{var}: {why}"), false));
            return;
        }
        updates.push((*var, Some(v.to_string())));
    }
    match save(file, &updates) {
        Ok(()) => {
            for (var, _) in &updates {
                if !editor.saved_this_session.contains(var) {
                    editor.saved_this_session.push(var);
                }
            }
            editor.drafts.clear();
            editor.notice = Some((
                "Saved. Close and reopen the app to start using the new keys.".into(),
                true,
            ));
        }
        Err(e) => {
            tracing::warn!("could not write {}: {e}", file.display());
            editor.notice = Some((format!("Could not save: {e}"), false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Awkward-but-legal characters survive a save/load round trip literally:
    /// single quotes stop dotenvy expanding `$VAR` or treating `#` as a
    /// comment.
    #[test]
    fn round_trips_literal_values() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("credentials.env");
        let tricky = r#"p@ss $HOME #not-a-comment "q" \n end"#;
        save(&file, &[("GEMINI_API_KEY", Some(tricky.into()))]).unwrap();
        save(&file, &[("UCDP_ACCESS_TOKEN", Some("tok".into()))]).unwrap();
        let read = read_file(&file);
        assert_eq!(read.get("GEMINI_API_KEY").map(String::as_str), Some(tricky));
        assert_eq!(
            read.get("UCDP_ACCESS_TOKEN").map(String::as_str),
            Some("tok")
        );

        save(&file, &[("GEMINI_API_KEY", None)]).unwrap();
        assert_eq!(saved_names(&file), vec!["UCDP_ACCESS_TOKEN".to_string()]);
    }

    /// The screen can only write the variables it lists.
    #[test]
    fn unknown_names_are_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("credentials.env");
        save(
            &file,
            &[
                ("PATH", Some("x".into())),
                ("GEMINI_API_KEY", Some("k".into())),
            ],
        )
        .unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("PATH="));
        assert!(text.contains("GEMINI_API_KEY='k'"));
    }

    #[test]
    fn rejects_what_the_file_cannot_hold() {
        assert!(reject_reason("it's").is_some());
        assert!(reject_reason("a\nb").is_some());
        assert!(reject_reason("$ok #fine \"too\"").is_none());
    }

    /// Every keyed variable a live source or the digest reads is offered
    /// here, except Telegram's (terminal sign-in) and ACLED's (worker-only:
    /// the desktop does not fetch ACLED).
    #[test]
    fn covers_every_credentialed_leg_except_telegram() {
        for subject in core_types::AttributionSubject::ALL {
            if subject == core_types::AttributionSubject::Source(core_types::SourceId::Acled) {
                continue;
            }
            let attr = core_types::attribution_for(subject);
            for var in attr.env_vars {
                if var.contains("TELEGRAM") {
                    continue;
                }
                assert!(is_known(var), "{var} has no field on Set up keys");
            }
        }
    }
}
