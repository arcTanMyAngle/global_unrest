//! Which GKG articles count as science & technology news: a title keyword
//! list and an organisation allowlist, applied only to articles the civic
//! gate in [`crate::gkg_themes`] has already rejected.
//!
//! GKG has no theme code for AI, chips, space or quantum computing, and the
//! theme codes that come closest (`WB_133_INFORMATION_AND_COMMUNICATION_
//! TECHNOLOGIES`, `EDUCATION`, …) tag about 40% on-topic articles, so this
//! gate reads the decoded `PAGE_TITLE` and the `V1Organizations` names
//! instead. Measured over eight live 15-minute windows (2026-12-22/23): about
//! 68 articles a window, about 80% on topic by eye, 91% of AI-titled
//! articles caught.
//!
//! 1. **Title.** A whole word or phrase from [`TITLE_PHRASES`] or a word
//!    starting with one of [`TITLE_PREFIXES`], case-insensitive, unless the
//!    title is about rocket fire ([`TITLE_VETO_PREFIXES`]). `AI` and `A.I.`
//!    count only as written, in capitals, so "ai" inside other words or
//!    names never does. Bare "rocket", "fusion" and "ESA" are left out on
//!    purpose: rocket attacks, fusion cuisine, and a word clash.
//! 2. **Organisation.** Or a science, space or AI organisation from
//!    [`ORGANISATIONS`] among the article's `V1Organizations` (organisations
//!    only, never people).
//! 3. **Not market news.** Either leg is void when the title reads as stock
//!    coverage ([`NOISE_PHRASES`], `NASDAQ:`/`NYSE:` tickers).
//!
//! An admitted article becomes media attention rows exactly like a civic
//! one, plus [`core_types::SCIENCE_TECH_TOPIC`] in its themes. That marker
//! keeps it out of every attention aggregate (CLAUDE.md rule 1).

/// Whole words and phrases, lowercase, words separated by one space. Both
/// singular and plural are listed where both occur in titles.
pub const TITLE_PHRASES: &[&str] = &[
    // AI
    "artificial intelligence",
    "machine learning",
    "deep learning",
    "neural network",
    "neural networks",
    "llm",
    "llms",
    "large language model",
    "large language models",
    "chatbot",
    "chatbots",
    "chatgpt",
    "openai",
    "anthropic",
    "deepmind",
    // computing hardware
    "qubit",
    "qubits",
    "semiconductor",
    "semiconductors",
    "chipmaker",
    "chipmakers",
    "microchip",
    "microchips",
    "supercomputer",
    "supercomputers",
    "robot",
    "robots",
    "robotic",
    "robotics",
    "humanoid",
    "data center",
    "data centers",
    "data centre",
    "data centres",
    // space
    "nasa",
    "isro",
    "jaxa",
    "european space agency",
    "spacex",
    "starship",
    "blue origin",
    "launch rocket",
    "launches rocket",
    "launched rocket",
    "launch a rocket",
    "launches a rocket",
    "launched a rocket",
    "launch its rocket",
    "launches its rocket",
    "launched its rocket",
    "satellite",
    "satellites",
    "telescope",
    "telescopes",
    "asteroid",
    "asteroids",
    "comet",
    "comets",
    "spacecraft",
    "astronaut",
    "astronauts",
    "space station",
    "lunar",
    "mars rover",
    "exoplanet",
    "exoplanets",
    // research
    "scientist",
    "scientists",
    "researcher",
    "researchers",
    "study finds",
    "new study",
    "physicist",
    "physicists",
    "genome",
    "genomes",
    "gene editing",
    "crispr",
    "vaccine trial",
    "clinical trial",
    "fossil",
    "fossils",
    "dinosaur",
    "dinosaurs",
    "new species",
    "species discovered",
    "climate study",
    "cern",
    "nuclear fusion",
    "fusion reactor",
    // security
    "cyberattack",
    "cyberattacks",
    "cyber attack",
    "cyber attacks",
    "ransomware",
    "malware",
    "hacker",
    "hackers",
    "hacked",
    "zero day",
];

/// Phrases whose last word may run on: "quantum comput" is quantum
/// computer, computers and computing.
pub const TITLE_PREFIXES: &[&str] = &[
    "quantum comput",
    "quantum chip",
    "quantum physic",
    "rocket launch",
    "archaeolog",
    "data breach",
];

/// Rocket fire is conflict news: a title naming it gets nothing from the
/// title leg, whatever else it says.
pub const TITLE_VETO_PREFIXES: &[&str] = &[
    "rocket attack",
    "rockets attack",
    "rocket fire",
    "rockets fire",
    "rocket strike",
    "rockets strike",
];

/// Market coverage of tech companies, which would otherwise dominate.
pub const NOISE_PHRASES: &[&str] = &[
    "stock",
    "stocks",
    "shares",
    "price target",
    "earnings",
    "analyst",
    "analysts",
    "etf",
    "dividend",
    "buy rating",
    "sell rating",
    "market cap",
    "ipo",
];

/// Ticker prefixes, matched on the lowercased title as written.
pub const NOISE_TICKERS: &[&str] = &["nasdaq:", "nyse:"];

/// Organisations as GKG writes them in `V1Organizations` (lowercase).
pub const ORGANISATIONS: &[&str] = &[
    "nasa",
    "spacex",
    "blue origin",
    "european space agency",
    "indian space research organisation",
    "indian space research organization",
    "isro",
    "jaxa",
    "roscosmos",
    "china national space administration",
    "cern",
    "openai",
    "anthropic",
    "deepmind",
    "google deepmind",
    "nvidia",
    "taiwan semiconductor manufacturing",
    "tsmc",
    "asml",
    "arm holdings",
    "xai",
    "mistral ai",
    "hugging face",
    "national science foundation",
    "national institutes of health",
    "max planck",
    "royal society",
    "chinese academy of sciences",
    "world meteorological organization",
];

/// The title lowercased with every run of non-alphanumeric characters made
/// one space and a space at each end, so a phrase match is a substring
/// match with word boundaries for free: " robot " is a word, " robot" a
/// word start.
fn words(title: &str) -> String {
    let mut out = String::with_capacity(title.len() + 2);
    out.push(' ');
    for c in title.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

/// `phrase` as whole words in `words` (built by [`words`]).
fn has_phrase(words: &str, phrase: &str) -> bool {
    words.match_indices(phrase).any(|(i, _)| {
        words[..i].ends_with(' ') && words[i + phrase.len()..].starts_with(' ')
    })
}

/// `prefix` at a word start in `words`.
fn has_prefix(words: &str, prefix: &str) -> bool {
    words
        .match_indices(prefix)
        .any(|(i, _)| words[..i].ends_with(' '))
}

/// `AI` or `A.I.` as written, standing alone ("AI-powered" counts,
/// "OpenAI", "Ai Weiwei" and "said" do not).
fn has_capital_ai(title: &str) -> bool {
    let mut tokens = title.split(|c: char| !c.is_alphanumeric());
    if tokens.any(|t| t == "AI") {
        return true;
    }
    title.match_indices("A.I.").any(|(i, _)| {
        !title[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    })
}

/// Test 1: the title names a science or technology subject.
pub fn title_matches(title: &str) -> bool {
    title_leg(title, &words(title))
}

fn title_leg(title: &str, w: &str) -> bool {
    if TITLE_VETO_PREFIXES.iter().any(|p| has_prefix(w, p)) {
        return false;
    }
    has_capital_ai(title)
        || TITLE_PHRASES.iter().any(|p| has_phrase(w, p))
        || TITLE_PREFIXES.iter().any(|p| has_prefix(w, p))
}

/// Test 2: a `V1Organizations` name (`;`-separated) is on the allowlist.
pub fn organisation_matches(organisations: &str) -> bool {
    organisations
        .split(';')
        .map(str::trim)
        .any(|o| ORGANISATIONS.iter().any(|a| a.eq_ignore_ascii_case(o)))
}

/// Test 3: the title reads as market coverage.
pub fn is_market_noise(title: &str) -> bool {
    noise_leg(title, &words(title))
}

fn noise_leg(title: &str, w: &str) -> bool {
    let lower = title.to_lowercase();
    NOISE_TICKERS.iter().any(|t| lower.contains(t)) || NOISE_PHRASES.iter().any(|p| has_phrase(w, p))
}

/// All three tests, reading the title once. An article with no title is
/// never admitted: the title is both the main evidence and what the row
/// shows.
pub fn admits(title: Option<&str>, organisations: &str) -> bool {
    let Some(title) = title else {
        return false;
    };
    let w = words(title);
    (title_leg(title, &w) || organisation_matches(organisations)) && !noise_leg(title, &w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_lowercase_single_spaced_and_disjoint() {
        let all = TITLE_PHRASES
            .iter()
            .chain(TITLE_PREFIXES)
            .chain(TITLE_VETO_PREFIXES)
            .chain(NOISE_PHRASES)
            .chain(ORGANISATIONS);
        for p in all {
            assert_eq!(*p, p.to_lowercase(), "{p} must be lowercase");
            assert_eq!(p.trim(), *p, "{p} has edge spaces");
            assert!(!p.contains("  "), "{p} has a double space");
        }
        for p in TITLE_PHRASES.iter().chain(TITLE_PREFIXES) {
            assert_eq!(words(p).trim(), *p, "{p} would never match a title");
        }
        for p in TITLE_PHRASES {
            assert!(!NOISE_PHRASES.contains(p), "{p} is both topic and noise");
        }
    }

    /// Titles from the live 2026-12-22/23 GKG windows the gate measured.
    #[test]
    fn real_science_titles_are_kept() {
        for title in [
            "SpaceX scores its first double catch of Starship in Elon Musk's drive for full rocket reusability",
            "China's Kuaizhou rocket launches 2 satellites into space",
            "Researchers turn crop waste into potential space building materials",
            "MU researchers link overactive brain cells to age-related muscle weakness",
            "China's securities regulator vows to ramp up efforts against AI risks",
            "SG's Aleph Technologies secures $2m to scale industrial AI platform",
            "Baystreet.ca - Anthropic And OpenAI Launch Several New A.I. Models",
            "The Inside of The Human Womb Is Not as Dark as We Thought, Scientists Suggest",
            "China Is Teaching Its Robot Workers to Make Copies of Themselves",
            "NC to receive more than $2 million in AT&T data breach settlement",
        ] {
            assert!(admits(Some(title), ""), "should keep: {title}");
        }
    }

    #[test]
    fn real_off_topic_titles_are_rejected() {
        for title in [
            // Sport: the team, not the vehicle.
            "76ers, Rockets want to right ship amid frustrating stretches",
            "Israeli PM gifts Trump poignant tribute to fallen son crafted from Hamas rocket fragments in first meeting",
            "LIZ JONES: When my true love David died, his ex-wife was upset that I didn't speak at the memorial. Here's exactly what I would have said",
        ] {
            assert!(!admits(Some(title), ""), "should reject: {title}");
        }
    }

    #[test]
    fn rocket_fire_vetoes_the_title_leg() {
        assert!(!title_matches("Rocket attack on base as satellites track launchers"));
        assert!(!title_matches("Rockets fired at northern towns, researchers say"));
        assert!(title_matches("Rocket launches resume at Baikonur"));
    }

    #[test]
    fn market_coverage_is_noise_even_for_a_listed_company() {
        let title = "Nvidia Stock Just Had Its Second-Best Day of 2026. Is the Worst Over?";
        let orgs = "white house;department of justice;nvidia;senate banking committee";
        assert!(organisation_matches(orgs));
        assert!(!admits(Some(title), orgs));
        assert!(!admits(Some("Robotics maker (NASDAQ:RBT) beats on revenue"), ""));
        assert!(!admits(Some("Asian shares mostly fall after US approves chip exports controls"), "nvidia"));
    }

    #[test]
    fn an_allowlisted_organisation_admits_an_untagged_title() {
        // Live 2026-12-22: no keyword in the title, Nvidia in the organisations.
        let title = "US lawmakers pass chip export restrictions aimed at China";
        assert!(!title_matches(title));
        assert!(admits(
            Some(title),
            "european union;nvidia;united states;us commerce department"
        ));
        assert!(!admits(Some(title), "european union;united states"));
        // Organisations are matched whole, never as a substring.
        assert!(!organisation_matches("nasa grant recipients association"));
    }

    #[test]
    fn ai_counts_only_in_capitals_and_standing_alone() {
        assert!(has_capital_ai("AI-powered tutors arrive"));
        assert!(has_capital_ai("A.I. vs. a Killer Disease"));
        assert!(!has_capital_ai("OpenAI hires"));
        assert!(!has_capital_ai("Ai Weiwei opens a show"));
        assert!(!has_capital_ai("He said AIDS funding fell"));
        assert!(!has_capital_ai("NASA.I.T. campus"));
    }

    #[test]
    fn phrases_match_whole_words_and_prefixes_word_starts() {
        let w = words("Quantum-computing firm's robots; data-centre boom");
        assert!(has_prefix(&w, "quantum comput"));
        assert!(has_phrase(&w, "robots"));
        assert!(has_phrase(&w, "data centre"));
        assert!(!has_phrase(&w, "robot"));
        assert!(!has_phrase(&words("Lunarfest returns"), "lunar"));
        assert!(!has_prefix(&words("Paleoarchaeology"), "archaeolog"));
    }

    #[test]
    fn no_title_is_never_admitted() {
        assert!(!admits(None, "nasa"));
    }
}
