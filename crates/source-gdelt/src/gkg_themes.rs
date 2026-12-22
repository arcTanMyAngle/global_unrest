//! Which GKG articles count as civic attention: the theme allowlist, the
//! recurrence floor and the tone gate applied before [`crate::gkg`] turns an
//! article into records.
//!
//! GKG tags every article it reads, so the raw feed is mostly sport,
//! celebrity, retail and markets — the committed spike sample admits a
//! supermarket credit-card story because its text tripped
//! `NATURAL_DISASTER_CHILL`. Tagging is document-level and keyword-driven, so a
//! single broad theme is weak evidence: `KILL` alone fires on obituaries and
//! car crashes, `ARMEDCONFLICT` alone on a story about the Red Cross
//! headquarters building. Three cheap tests, all on fields already in the row:
//!
//! 1. **Relevance.** At least one [`SPECIFIC`] theme, or at least two
//!    distinct [`BROAD`] themes.
//! 2. **Recurrence.** Allowlisted themes occur at least [`MIN_OCCURRENCES`]
//!    times in `V2EnhancedThemes` (one entry per character offset), so a
//!    passing mention in an unrelated story does not qualify.
//! 3. **Tone.** The V1.5 document tone is at most [`MAX_TONE`]. Coverage of
//!    conflict, disaster, crime and outages reads negative; the leftover
//!    false positives (holiday features, product promotions) mostly do not.
//!
//! Measured on the live 2026-12-22 22:00 UTC window: 1,184 articles, 449
//! matching any allowlisted theme, 188 (16%) passing all three. What still
//! passes is plausible rather than clean — this is attention to a topic, not
//! a verified event, and it is labelled as media attention throughout.
//!
//! The themes cover conflict, protest, disaster, health emergency, political
//! crisis, infrastructure outage, crime and terror. Every name below was
//! checked against GDELT's published theme lookup (`LOOKUP-GKGTHEMES.TXT`).
//! The `TAX_TERROR_GROUP_*` taxonomy is deliberately absent: it also tags
//! ordinary political parties.

/// Themes that are enough on their own: specific to the kind of event.
pub const SPECIFIC: &[&str] = &[
    // conflict
    "insurgency",
    "ceasefire",
    "landmine",
    "mil_mercenaries",
    "self_identified_atrocity",
    // protest
    "violent_unrest",
    "unrest_crackdown",
    "unrest_policebrutality",
    "unrest_hungerstrike",
    "unrest_stonethrowing",
    "unrest_molotovcocktail",
    "curfew",
    // disaster (specific natural hazards are in SPECIFIC_PREFIXES)
    "emerg_masscasualty",
    "emerg_hazmat",
    "emerg_industrialaccident",
    "self_identified_humanitarian_crisis",
    "aviation_incident",
    "rail_incident",
    // health emergency
    "tax_disease_plague",
    "tax_disease_ebola",
    "tax_disease_cholera",
    "tax_disease_measles",
    "tax_disease_dengue",
    // political crisis
    "political_turmoil",
    "state_of_emergency",
    "impeachment",
    "election_fraud",
    // infrastructure outage
    "power_outage",
    "internet_blackout",
    "cyber_attack",
    // crime
    "crime_illegal_drugs",
    "crime_cartels",
    "crime_looting",
    "crm_arson",
    "kidnap",
    "human_trafficking",
    "assassination",
    "maritime_piracy",
    // terror
    "terror",
    "suicide_attack",
    "jihad",
    "release_hostage",
];

/// Theme prefixes that are enough on their own: GKG spells one hazard many
/// ways (`NATURAL_DISASTER_FLOOD`, `_FLOODS`, `_FLOODING`, `_FLOODWATERS`, …).
/// Weather words such as `_ICE`, `_CHILL` and `_HEAVY_RAIN` are left out on
/// purpose: they fire on everyday forecasts and figures of speech.
pub const SPECIFIC_PREFIXES: &[&str] = &[
    "natural_disaster_earthquake",
    "natural_disaster_aftershock",
    "natural_disaster_tremor",
    "natural_disaster_tsunami",
    "natural_disaster_flood",
    "natural_disaster_flash_flood",
    "natural_disaster_hurricane",
    "natural_disaster_typhoon",
    "natural_disaster_cyclone",
    "natural_disaster_tropical_",
    "natural_disaster_tornado",
    "natural_disaster_wildfire",
    "natural_disaster_forest_fire",
    "natural_disaster_bushfire",
    "natural_disaster_volcan",
    "natural_disaster_eruption",
    "natural_disaster_lava",
    "natural_disaster_landslide",
    "natural_disaster_mudslide",
    "natural_disaster_avalanche",
    "natural_disaster_drought",
    "natural_disaster_famine",
    "natural_disaster_heat_wave",
    "natural_disaster_blizzard",
    "natural_disaster_winter_storm",
    "natural_disaster_storm_surge",
    "natural_disaster_monsoon",
    "manmade_disaster_power_outage",
    "manmade_disaster_power_failure",
];

/// Themes that count only alongside a second allowlisted theme: on topic,
/// but tagged so liberally that one alone is mostly noise.
pub const BROAD: &[&str] = &[
    "armedconflict",
    "kill",
    "rebellion",
    "rebels",
    "blockade",
    "seige", // sic: GDELT's spelling
    "peacekeeping",
    "unrest_belligerent",
    "wb_2462_political_violence_and_war",
    "extremism",
    "protest",
    "strike",
    "disaster_fire",
    "evacuation",
    "displaced",
    "refugees",
    "health_pandemic",
    "wb_2165_health_emergencies",
    "tax_disease_outbreak",
    "tax_disease_epidemic",
    "crime_common_robbery",
    "organized_crime",
    "drug_trade",
    "smuggling",
];

/// Allowlisted theme occurrences (`V2EnhancedThemes` entries) an article
/// needs; one is a passing mention.
pub const MIN_OCCURRENCES: usize = 2;

/// The highest V1.5 document tone an article may have (GDELT's scale runs
/// −100..+100; news sits mostly within ±10).
pub const MAX_TONE: f64 = -1.0;

/// How strongly one theme speaks for civic attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeWeight {
    Specific,
    Broad,
}

/// The allowlist weight of one lowercased theme code, `None` when it is not
/// on the allowlist.
pub fn weight(theme: &str) -> Option<ThemeWeight> {
    if SPECIFIC.contains(&theme) || SPECIFIC_PREFIXES.iter().any(|p| theme.starts_with(p)) {
        Some(ThemeWeight::Specific)
    } else if BROAD.contains(&theme) {
        Some(ThemeWeight::Broad)
    } else {
        None
    }
}

/// Test 1: one specific theme, or two distinct broad ones. `themes` are the
/// article's lowercased, deduplicated document themes.
pub fn is_relevant(themes: &[String]) -> bool {
    let mut broad = 0usize;
    for theme in themes {
        match weight(theme) {
            Some(ThemeWeight::Specific) => return true,
            Some(ThemeWeight::Broad) => broad += 1,
            None => {}
        }
    }
    broad >= 2
}

/// Test 2: how many `V2EnhancedThemes` entries (`THEME,offset;…`) are
/// allowlisted. Case-insensitive.
pub fn occurrences(enhanced_themes: &str) -> usize {
    enhanced_themes
        .split(';')
        .filter_map(|entry| entry.split(',').next())
        .map(str::trim)
        .filter(|t| !t.is_empty() && weight(&t.to_ascii_lowercase()).is_some())
        .count()
}

/// All three tests. `tone` is the V1.5 document tone; an article whose tone
/// is missing or unparseable fails the gate rather than skipping it.
pub fn admits(themes: &[String], enhanced_themes: &str, tone: Option<f64>) -> bool {
    is_relevant(themes)
        && occurrences(enhanced_themes) >= MIN_OCCURRENCES
        && tone.is_some_and(|t| t <= MAX_TONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn themes(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn allowlists_are_lowercase_and_disjoint() {
        for t in SPECIFIC.iter().chain(SPECIFIC_PREFIXES).chain(BROAD) {
            assert_eq!(*t, t.to_ascii_lowercase(), "{t} must be lowercase");
        }
        for t in BROAD {
            assert_eq!(
                weight(t),
                Some(ThemeWeight::Broad),
                "{t} also matches SPECIFIC"
            );
        }
    }

    #[test]
    fn one_specific_theme_is_relevant() {
        assert!(is_relevant(&themes(&["tax_fncact", "terror"])));
        assert!(is_relevant(&themes(&["natural_disaster_flooding"])));
        assert!(is_relevant(&themes(&["natural_disaster_earthquakes"])));
    }

    #[test]
    fn one_broad_theme_is_not_but_two_are() {
        assert!(!is_relevant(&themes(&["kill", "tax_fncact"])));
        assert!(!is_relevant(&themes(&["armedconflict"])));
        assert!(is_relevant(&themes(&["kill", "armedconflict"])));
    }

    #[test]
    fn retail_and_weather_words_are_not_relevant() {
        // The committed spike sample's supermarket credit-card story.
        assert!(!is_relevant(&themes(&[
            "tax_fncact",
            "natural_disaster_chill",
            "tax_econ_price"
        ])));
        assert!(!is_relevant(&themes(&[
            "natural_disaster_ice",
            "natural_disaster_heavy_rain"
        ])));
        // Political parties ride the terror-group taxonomy; it is not listed.
        assert!(!is_relevant(&themes(&[
            "tax_terror_group_bharatiya_janata_party"
        ])));
    }

    #[test]
    fn occurrences_count_allowlisted_offsets() {
        let enhanced = "PROTEST,120;TAX_FNCACT,40;PROTEST,880;KILL,1020;";
        assert_eq!(occurrences(enhanced), 3);
        assert_eq!(occurrences(""), 0);
    }

    #[test]
    fn admits_needs_relevance_recurrence_and_negative_tone() {
        let t = themes(&["protest", "violent_unrest"]);
        let enhanced = "PROTEST,10;VIOLENT_UNREST,300";
        assert!(admits(&t, enhanced, Some(-4.2)));
        assert!(!admits(&t, enhanced, Some(0.5)), "positive tone");
        assert!(!admits(&t, enhanced, None), "missing tone");
        assert!(!admits(&t, "PROTEST,10", Some(-4.2)), "single mention");
        assert!(!admits(&themes(&["kill"]), "KILL,1;KILL,2", Some(-6.0)));
    }
}
