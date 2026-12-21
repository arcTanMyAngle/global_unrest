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

use egui::{Id, RichText, Ui};

use crate::style::{GOOD as OK, TEXT_DIM, TEXT_STRONG as TEXT_LEAD, WARN};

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
        title: "Conflict events (UCDP)",
        unlocks: "Adds researcher-checked conflict events to the map, refreshed daily.",
        get_it: "Request a free personal access token",
        get_it_url: "https://ucdp.uu.se/apidocs/",
        fields: &[KeyField {
            var: "UCDP_ACCESS_TOKEN",
            label: "Access token",
            secret: true,
        }],
    },
    KeyGroup {
        title: "Daily Events summaries (Google Gemini)",
        unlocks: "Lets the Daily Events page write a summary of a day you pick, only when you ask.",
        get_it: "Create an API key in Google AI Studio",
        get_it_url: "https://aistudio.google.com/apikey",
        fields: &[KeyField {
            var: "GEMINI_API_KEY",
            label: "API key",
            secret: true,
        }],
    },
    KeyGroup {
        title: "City crime totals (optional token)",
        unlocks: "Already works without a key. A free app token gives you the city \
                  data portals' own request allowance instead of a shared one.",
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

/// The keys section's fold state lives under this id, so a feed row can
/// unfold it.
const KEYS_SECTION_ID: &str = "les_settings_keys_section";

/// Unfold the keys section (a feed row's "Add key" button).
pub fn open_keys_section(ctx: &egui::Context) {
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
        ctx,
        Id::new(KEYS_SECTION_ID),
        false,
    );
    state.set_open(true);
    state.store(ctx);
}

/// What the Telegram card tells a person to run. Kept here so the copy
/// button and the README cannot disagree silently: a test pins it.
const TELEGRAM_LOGIN_CMD: &str =
    "cargo run -p source-telegram --features live --example login_setup";

/// Draw the "Keys" card: one row per keyed feed with its status, a link to
/// get the key, a box to paste it, and its own Save button.
pub fn show(editor: &mut KeyEditor, ui: &mut Ui) {
    // Readable rows on a wide window; the feed list below shares this ui and
    // so the same width.
    ui.set_max_width(820.0);
    let file = path();
    let in_file = saved_names(&file);
    let missing = KEYS
        .iter()
        .filter(|g| g.fields.iter().any(|f| !is_set(f.var)))
        .count();
    let telegram_ready = is_set("TELEGRAM_API_ID") && is_set("TELEGRAM_API_HASH");
    let missing = missing + usize::from(!telegram_ready);

    ui.label(
        RichText::new(
            "Most feeds work straight away. A few extras need a free key or sign-in; \
             everything here is optional.",
        )
        .color(TEXT_DIM),
    );
    ui.add_space(6.0);

    let header = if missing == 0 {
        "Set up keys: all set".to_string()
    } else {
        format!(
            "Set up keys: {missing} optional extra{} to set up",
            if missing == 1 { "" } else { "s" }
        )
    };
    // Folded by default: the feed list is the basics, keys are optional
    // extras. A feed row that needs a key unfolds it (`open_keys_section`).
    egui::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        Id::new(KEYS_SECTION_ID),
        false,
    )
    .show_header(ui, |ui| {
        ui.label(RichText::new(header).size(15.0).strong().color(TEXT_LEAD));
    })
    .body(|ui| {
        for group in KEYS {
            key_card(editor, ui, group, &in_file);
            ui.add_space(4.0);
        }
        telegram_card(ui, telegram_ready);
        if let Some((msg, good)) = &editor.notice {
            ui.add_space(2.0);
            ui.label(RichText::new(msg).color(if *good { OK } else { WARN }));
        }
        ui.add_space(6.0);
        privacy_note(ui, &file);
    });
    ui.add_space(6.0);
}

/// What happens to a pasted key, in plain words. Every claim here is in
/// docs/SAFETY_AND_PRIVACY.md hard rule 5 and the module docs above.
fn privacy_note(ui: &mut Ui, file: &Path) {
    crate::settings_screen::card(ui, |ui| {
        ui.label(
            RichText::new("Where your keys go")
                .strong()
                .color(TEXT_LEAD),
        );
        for line in [
            "Saved only on this computer, never in the project folder.",
            "Never shown again or written to the log: this page only says set or not set.",
            "Each key is sent only to the service it belongs to.",
            "New keys start working the next time you open the app.",
        ] {
            ui.horizontal(|ui| {
                crate::style::dot_swatch(ui, OK);
                ui.label(RichText::new(line).small().color(TEXT_DIM));
            });
        }
        ui.label(
            RichText::new(format!(
                "File: {} (delete it to forget every saved key). Keys in the environment or a .env file win over it.",
                file.display()
            ))
            .small()
            .color(TEXT_DIM),
        );
    });
}

fn key_card(editor: &mut KeyEditor, ui: &mut Ui, group: &KeyGroup, in_file: &[String]) {
    let all_set = group.fields.iter().all(|f| is_set(f.var));
    let restart = group
        .fields
        .iter()
        .any(|f| editor.saved_this_session.contains(&f.var));
    crate::settings_screen::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(group.title).strong().color(TEXT_LEAD));
                ui.label(RichText::new(group.unlocks).small().color(TEXT_DIM));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (text, colour) = if restart {
                    ("Saved: restart to use", OK)
                } else if all_set {
                    ("Set", OK)
                } else {
                    ("Not set", WARN)
                };
                crate::settings_screen::pill(ui, text, colour);
            });
        });
        for field in group.fields {
            key_row(editor, ui, field, in_file);
        }
        ui.hyperlink_to(
            RichText::new(format!("{} ↗", group.get_it)).small(),
            group.get_it_url,
        );
    });
}

fn key_row(editor: &mut KeyEditor, ui: &mut Ui, field: &KeyField, in_file: &[String]) {
    let saved_here = in_file.iter().any(|n| n == field.var);
    let set = is_set(field.var) || saved_here;
    let mut save_now = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(field.label).color(TEXT_DIM));
        let draft = editor.drafts.entry(field.var).or_default();
        let response = ui
            .add(
                egui::TextEdit::singleline(draft)
                    .password(field.secret)
                    .hint_text(if set {
                        "set: paste a new one to replace it"
                    } else {
                        "paste here"
                    })
                    .desired_width(280.0),
            )
            .on_hover_text(format!("Stored as {}", field.var));
        let has_text = !draft.trim().is_empty();
        if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && has_text {
            save_now = true;
        }
        if ui
            .add_enabled(has_text, egui::Button::new("Save"))
            .on_hover_text("Saves to this computer only")
            .clicked()
        {
            save_now = true;
        }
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
                            "Removed the {}. Restart the app for it to take effect.",
                            field.label.to_lowercase()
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
    if save_now {
        save_field(editor, &path(), field);
    }
}

/// Telegram cannot be set up from a text box (it needs an interactive sign-in
/// that writes a local session file), so its card explains the two steps and
/// offers the command to copy.
fn telegram_card(ui: &mut Ui, ready: bool) {
    crate::settings_screen::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("Telegram chatter").strong().color(TEXT_LEAD));
                ui.label(
                    RichText::new(
                        "Counts from public channels. Needs a dedicated Telegram account \
                         and a one-time sign-in from a terminal.",
                    )
                    .small()
                    .color(TEXT_DIM),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ready {
                    crate::settings_screen::pill(ui, "ID and hash set", OK);
                } else {
                    crate::settings_screen::pill(ui, "Needs sign-in", WARN);
                }
            });
        });
        // The ID and hash being set says nothing about the session file the
        // sign-in writes, so the sign-in step stays visible either way; the
        // Telegram feed row below reports whether it is actually signed in.
        let step1 = if ready {
            "1. TELEGRAM_API_ID and TELEGRAM_API_HASH are set."
        } else {
            "1. Put TELEGRAM_API_ID and TELEGRAM_API_HASH in a .env file."
        };
        ui.label(
            RichText::new(step1)
                .small()
                .color(if ready { OK } else { TEXT_DIM }),
        );
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("2. Sign in once, in a terminal:")
                    .small()
                    .color(TEXT_DIM),
            );
            ui.label(
                RichText::new(TELEGRAM_LOGIN_CMD)
                    .monospace()
                    .small()
                    .color(TEXT_LEAD),
            );
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(TELEGRAM_LOGIN_CMD.to_string());
            }
        });
        ui.hyperlink_to(
            RichText::new("Get an API ID and hash ↗").small(),
            "https://my.telegram.org/apps",
        );
    });
}

/// Save one field's draft. Drafts for other fields are left alone.
fn save_field(editor: &mut KeyEditor, file: &Path, field: &KeyField) {
    let Some(value) = editor.drafts.get(field.var).map(|v| v.trim().to_string()) else {
        return;
    };
    if value.is_empty() {
        return;
    }
    if let Some(why) = reject_reason(&value) {
        editor.notice = Some((format!("{}: {why}", field.label), false));
        return;
    }
    match save(file, &[(field.var, Some(value))]) {
        Ok(()) => {
            if !editor.saved_this_session.contains(&field.var) {
                editor.saved_this_session.push(field.var);
            }
            editor.drafts.remove(field.var);
            editor.notice = Some((
                "Saved. Close and reopen the app to start using it.".into(),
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

    /// The command the Telegram card copies must be the one the README
    /// documents.
    #[test]
    fn telegram_command_matches_the_readme() {
        let readme = include_str!("../../../README.md");
        assert!(
            readme.contains(TELEGRAM_LOGIN_CMD),
            "README lost {TELEGRAM_LOGIN_CMD}"
        );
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
