//! Which country a Current events item is about.
//!
//! An item is one edited sentence ("The Brazilian state of Mato Grosso
//! establishes a reserve ... between Bolivia and Brazil") plus the wiki links
//! inside it and the ongoing-story topics it is filed under. The resolver
//! turns that into **one** country, or into nothing at all.
//!
//! # Lexicon
//!
//! Built once per source from the bundled Natural Earth files: every
//! country's own name, [`ALIASES`] (prose spellings of the same country),
//! [`DEMONYMS`] (nationality adjectives and their plurals), the bundled
//! populated places (standing for their country, never for a point), the
//! [`UNPLACEABLE`] places that are real but have no geometry in the 1:110m
//! countries file (Gibraltar, Dominica, Singapore, …), and [`SKIP`] phrases
//! that contain a country token without being about that country ("South
//! China Sea", "New Mexico") or that fit several countries ("Korean",
//! "Dominican"). It is one hash map from a lowercase token window to an
//! entry; a scan tries the longest window at each position first and
//! consumes what it matched, so a text is read in one pass of at most
//! `max_words` lookups per token, whatever the size of the lexicon.
//!
//! # Choosing
//!
//! 1. **Topics first.** The ongoing-story topics are the editors' own filing
//!    ("Myanmar civil war", "Colombia–Cuba relations"). Each topic counts a
//!    country it *names* once; demonyms and cities do not count here
//!    ("Russo-Ukrainian war" says nothing about whose territory an item is
//!    on). The country named by the most topics wins — unless the sentence
//!    puts another country of the same filing in a locative phrase ("…
//!    aircraft from a base in the United Kingdom", filed under "2026 Iran
//!    war"), because the filing says which story and the locative phrase
//!    says where. When several share the top count, the item's own evidence
//!    (step 2) decides among them only.
//! 2. **The item's evidence.** Each country scores its single strongest
//!    mention in the sentence — a name, more when it sits in a locative
//!    phrase ("in Gomel, *Belarus*", "off *Djibouti*", "a drone attack on
//!    *Kyiv*"), less for a demonym or a city outside a locative phrase —
//!    plus a bonus for the leading place (the subject; every member of a
//!    coordinated subject such as "Peru and Chile sign …"), and small bonuses
//!    for being named twice, for a wiki link naming it, and for a topic
//!    carrying its demonym. Mentions are not summed (see the weights below).
//!    A flag state ("a *Dominica*-flagged tanker") is not where anything
//!    happened and is ignored.
//! 3. **Ties are not broken by guessing.** If two candidates share the top
//!    score, or the winner is an unplaceable place, the item is left
//!    unresolved (CLAUDE.md rule 3): it is better to drop an item than to
//!    shade a country it is not about.
//!
//! The whole procedure is deterministic: no ordering of a hash map or of the
//! lexicon tables ever decides between two candidates. The
//! `resolve_probe` example replays saved day pages through it offline.

use std::collections::HashMap;

use geo_utils::{CityIndex, CountryIndex};

// Item-evidence weights. A country's score is its single best mention in
// the sentence plus small bonuses. Mentions are not summed:
// editors repeat and cross-link the context of a story ("[[France|French]]
// [[National Assembly (France)|lawmakers]]", "[[Mass media in France|...]]"),
// so counting them rewards whichever country has the most Wikipedia
// articles, not the one the item happened in.

/// A country named in the sentence.
const W_NAME: u32 = 6;
/// Extra for a name in a locative phrase ("in Gomel, *Belarus*", "off
/// *Djibouti*", "strikes *Ukraine*"): the phrase that says where.
const W_LOCATIVE: u32 = 6;
/// A demonym in the sentence ("Indonesian", "Brazilian"): usually an actor,
/// so below a name.
const W_DEMONYM: u32 = 4;
/// Extra for the first place the sentence names: the subject phrase.
const W_LEADING: u32 = 4;
/// A wiki link that names the country.
const W_LINKED: u32 = 2;
/// The sentence names the country more than once ("Bangladeshi airspace ...
/// Bangladesh Air Force").
const W_REPEATED: u32 = 2;
/// A topic carries the country's demonym ("Mexican drug war", "Nigerian
/// bandit conflict"). Half the smallest other weight: it breaks ties and
/// places an item that names nothing else, but never outweighs anything the
/// item itself says.
const W_TOPIC_DEMONYM: u32 = 1;

/// Prose spellings of countries Natural Earth names differently, mapped to
/// the ISO alpha-3 whose bundled centroid is then used. A spelling, never a
/// coordinate. Every ISO here must exist in the bundled file (tested).
const ALIASES: &[(&str, &str)] = &[
    ("united states", "USA"),
    ("usa", "USA"),
    ("u s", "USA"),
    ("u s a", "USA"),
    ("america", "USA"),
    ("uk", "GBR"),
    ("u k", "GBR"),
    ("britain", "GBR"),
    ("great britain", "GBR"),
    // No separate admin-0 geometry; at country precision these are the UK.
    ("england", "GBR"),
    ("scotland", "GBR"),
    ("wales", "GBR"),
    ("northern ireland", "GBR"),
    ("uae", "ARE"),
    ("drc", "COD"),
    ("dr congo", "COD"),
    ("democratic republic of congo", "COD"),
    ("democratic republic of the congo", "COD"),
    ("congo kinshasa", "COD"),
    ("republic of congo", "COG"),
    ("republic of the congo", "COG"),
    ("congo brazzaville", "COG"),
    ("ivory coast", "CIV"),
    ("cote d ivoire", "CIV"),
    ("burma", "MMR"),
    ("holland", "NLD"),
    ("czech republic", "CZE"),
    ("south sudan", "SSD"),
    ("central african republic", "CAF"),
    ("equatorial guinea", "GNQ"),
    ("bosnia", "BIH"),
    ("bosnia and herzegovina", "BIH"),
    ("republika srpska", "BIH"),
    ("dominican republic", "DOM"),
    ("western sahara", "ESH"),
    ("northern cyprus", "CYN"),
    ("solomon islands", "SLB"),
    ("falkland islands", "FLK"),
    ("turkiye", "TUR"),
    ("türkiye", "TUR"),
    ("macedonia", "MKD"),
    ("swaziland", "SWZ"),
    ("eswatini", "SWZ"),
    ("east timor", "TLS"),
    ("dprk", "PRK"),
    ("russian federation", "RUS"),
    ("trinidad", "TTO"),
    ("méxico", "MEX"),
    ("viet nam", "VNM"),
    ("republic of korea", "KOR"),
    ("state of palestine", "PSE"),
    // Gaza and the West Bank have no separate admin-0 geometry.
    ("gaza", "PSE"),
    ("gaza strip", "PSE"),
    ("west bank", "PSE"),
    // A Nigerian state, not the neighbouring country.
    ("niger state", "NGA"),
    ("niger delta", "NGA"),
];

/// Nationality adjectives. In edited prose these usually name an actor
/// ("Russian drones strike Kharkiv, Ukraine"), so they score below a name;
/// but an item whose only place word is a demonym ("An Indonesian military
/// helicopter crashes") is still about that country. Plurals are added
/// automatically. Ambiguous ones ("Korean", "Congolese", "Dominican",
/// "Guinean") are in [`SKIP`] instead.
const DEMONYMS: &[(&str, &str)] = &[
    // Europe and the Caucasus.
    ("ukrainian", "UKR"),
    ("russian", "RUS"),
    // Combining forms, as in "Russo-Ukrainian war" and "Sino-Indian border".
    ("russo", "RUS"),
    ("sino", "CHN"),
    ("belarusian", "BLR"),
    ("moldovan", "MDA"),
    ("lithuanian", "LTU"),
    ("latvian", "LVA"),
    ("estonian", "EST"),
    ("finnish", "FIN"),
    ("swedish", "SWE"),
    ("norwegian", "NOR"),
    ("danish", "DNK"),
    ("icelandic", "ISL"),
    ("irish", "IRL"),
    ("northern irish", "GBR"),
    ("british", "GBR"),
    ("scottish", "GBR"),
    ("welsh", "GBR"),
    ("french", "FRA"),
    ("german", "DEU"),
    ("dutch", "NLD"),
    ("belgian", "BEL"),
    ("luxembourgish", "LUX"),
    ("swiss", "CHE"),
    ("austrian", "AUT"),
    ("italian", "ITA"),
    ("spanish", "ESP"),
    ("portuguese", "PRT"),
    ("greek", "GRC"),
    ("polish", "POL"),
    ("czech", "CZE"),
    ("slovak", "SVK"),
    ("slovenian", "SVN"),
    ("hungarian", "HUN"),
    ("romanian", "ROU"),
    ("bulgarian", "BGR"),
    ("serbian", "SRB"),
    ("serb", "SRB"),
    ("croatian", "HRV"),
    ("bosnian", "BIH"),
    ("montenegrin", "MNE"),
    ("albanian", "ALB"),
    ("kosovar", "KOS"),
    ("macedonian", "MKD"),
    ("cypriot", "CYP"),
    ("armenian", "ARM"),
    ("azerbaijani", "AZE"),
    ("georgian", "GEO"),
    // Middle East and North Africa.
    ("turkish", "TUR"),
    ("israeli", "ISR"),
    ("palestinian", "PSE"),
    ("syrian", "SYR"),
    ("lebanese", "LBN"),
    ("iranian", "IRN"),
    ("iraqi", "IRQ"),
    ("yemeni", "YEM"),
    ("saudi", "SAU"),
    ("emirati", "ARE"),
    ("qatari", "QAT"),
    ("kuwaiti", "KWT"),
    ("omani", "OMN"),
    ("jordanian", "JOR"),
    ("egyptian", "EGY"),
    ("libyan", "LBY"),
    ("tunisian", "TUN"),
    ("algerian", "DZA"),
    ("moroccan", "MAR"),
    ("sahrawi", "ESH"),
    // Sub-Saharan Africa.
    ("sudanese", "SDN"),
    ("south sudanese", "SSD"),
    ("somali", "SOM"),
    ("ethiopian", "ETH"),
    ("eritrean", "ERI"),
    ("djiboutian", "DJI"),
    ("kenyan", "KEN"),
    ("ugandan", "UGA"),
    ("rwandan", "RWA"),
    ("burundian", "BDI"),
    ("tanzanian", "TZA"),
    ("zambian", "ZMB"),
    ("zimbabwean", "ZWE"),
    ("malawian", "MWI"),
    ("mozambican", "MOZ"),
    ("angolan", "AGO"),
    ("namibian", "NAM"),
    ("botswanan", "BWA"),
    ("south african", "ZAF"),
    ("malagasy", "MDG"),
    ("nigerian", "NGA"),
    ("nigerien", "NER"),
    ("ghanaian", "GHA"),
    ("togolese", "TGO"),
    ("beninese", "BEN"),
    ("malian", "MLI"),
    ("burkinabe", "BFA"),
    ("burkinabé", "BFA"),
    ("senegalese", "SEN"),
    ("gambian", "GMB"),
    ("mauritanian", "MRT"),
    ("liberian", "LBR"),
    ("sierra leonean", "SLE"),
    ("ivorian", "CIV"),
    ("cameroonian", "CMR"),
    ("chadian", "TCD"),
    ("gabonese", "GAB"),
    ("equatoguinean", "GNQ"),
    ("equatorial guinean", "GNQ"),
    // Asia and the Pacific.
    ("afghan", "AFG"),
    ("pakistani", "PAK"),
    ("indian", "IND"),
    ("bangladeshi", "BGD"),
    ("nepali", "NPL"),
    ("nepalese", "NPL"),
    ("bhutanese", "BTN"),
    ("sri lankan", "LKA"),
    ("burmese", "MMR"),
    ("thai", "THA"),
    ("laotian", "LAO"),
    ("cambodian", "KHM"),
    ("vietnamese", "VNM"),
    ("filipino", "PHL"),
    ("philippine", "PHL"),
    ("indonesian", "IDN"),
    ("malaysian", "MYS"),
    ("bruneian", "BRN"),
    ("chinese", "CHN"),
    ("taiwanese", "TWN"),
    ("japanese", "JPN"),
    ("north korean", "PRK"),
    ("south korean", "KOR"),
    ("mongolian", "MNG"),
    ("kazakh", "KAZ"),
    ("kazakhstani", "KAZ"),
    ("uzbek", "UZB"),
    ("tajik", "TJK"),
    ("kyrgyz", "KGZ"),
    ("turkmen", "TKM"),
    ("australian", "AUS"),
    ("papua new guinean", "PNG"),
    ("fijian", "FJI"),
    // The Americas.
    ("american", "USA"),
    ("canadian", "CAN"),
    ("mexican", "MEX"),
    ("guatemalan", "GTM"),
    ("belizean", "BLZ"),
    ("honduran", "HND"),
    ("salvadoran", "SLV"),
    ("nicaraguan", "NIC"),
    ("costa rican", "CRI"),
    ("panamanian", "PAN"),
    ("haitian", "HTI"),
    ("cuban", "CUB"),
    ("jamaican", "JAM"),
    ("puerto rican", "PRI"),
    ("trinidadian", "TTO"),
    ("venezuelan", "VEN"),
    ("colombian", "COL"),
    ("ecuadorian", "ECU"),
    ("peruvian", "PER"),
    ("bolivian", "BOL"),
    ("chilean", "CHL"),
    ("argentine", "ARG"),
    ("argentinian", "ARG"),
    ("brazilian", "BRA"),
    ("uruguayan", "URY"),
    ("paraguayan", "PRY"),
    ("guyanese", "GUY"),
    ("surinamese", "SUR"),
    ("greenlandic", "GRL"),
];

/// Real places that the bundled 1:110m countries file has no geometry for:
/// microstates, small island states, and territories. Recognising them
/// matters even though they can never be shaded: an item about Gibraltar
/// that also mentions Spain must not be placed in Spain. When one of these
/// wins, the item is left unresolved. First spelling is the label.
const UNPLACEABLE: &[&[&str]] = &[
    &["gibraltar", "gibraltarian", "gibraltarians"],
    &["dominica"],
    &["singapore", "singaporean", "singaporeans"],
    &["hong kong", "hongkonger", "hongkongers"],
    &["macau", "macao", "macanese"],
    &["bahrain", "bahraini", "bahrainis"],
    &["malta", "maltese"],
    &["maldives", "maldivian", "maldivians"],
    &["mauritius", "mauritian", "mauritians"],
    &["seychelles", "seychellois"],
    &["comoros", "comorian", "comorians"],
    &["cape verde", "cabo verde", "cape verdean", "cape verdeans"],
    &["sao tome and principe", "são tomé and príncipe"],
    &["monaco", "monegasque"],
    &["andorra", "andorran"],
    &["liechtenstein"],
    &["san marino", "sammarinese"],
    &["vatican city", "vatican", "holy see"],
    &["barbados", "barbadian", "barbadians", "bajan"],
    &["grenada", "grenadian", "grenadians"],
    &["saint lucia", "st lucia"],
    &["saint kitts and nevis", "st kitts and nevis"],
    &[
        "saint vincent and the grenadines",
        "st vincent and the grenadines",
    ],
    &["antigua and barbuda", "antigua"],
    &["samoa", "samoan", "samoans"],
    &["american samoa"],
    &["tonga", "tongan", "tongans"],
    &["tuvalu"],
    &["kiribati"],
    &["nauru"],
    &["palau"],
    &["marshall islands"],
    &["micronesia"],
    &["guam"],
    &["bermuda"],
    &["aruba"],
    &["curacao", "curaçao"],
    &["cayman islands"],
    &["isle of man"],
    &["faroe islands"],
    &["french polynesia", "tahiti"],
    &["reunion", "réunion"],
    &["martinique"],
    &["guadeloupe"],
    &["mayotte"],
];

/// Phrases consumed without effect: they contain a country token but are not
/// about that country, or they fit several countries equally.
const SKIP: &[&str] = &[
    // Seas and rivers named after a country.
    "south china sea",
    "east china sea",
    "sea of japan",
    "indian ocean",
    "gulf of mexico",
    "gulf of guinea",
    "gulf of oman",
    "niger river",
    "congo river",
    "congo basin",
    // Places elsewhere that contain a country's name.
    "new mexico",
    "new south wales",
    "new guinea",
    "new england",
    "new jersey",
    // Continental and ethnic labels, not a country.
    "latin america",
    "latin american",
    "south america",
    "south american",
    "north america",
    "north american",
    "central america",
    "central american",
    "native american",
    "native americans",
    "african american",
    "african americans",
    // Ambiguous between countries.
    "korea",
    "korean",
    "koreans",
    "congo",
    "congolese",
    "guinean",
    "guineans",
    "dominican",
    "dominicans",
    // Country names that are also common given names or a US state; a wiki
    // link to the country's own article still counts (see `LINK_TITLES`).
    "georgia",
    "jordan",
    "chad",
];

/// Wiki link targets that name a country exactly but whose bare token is in
/// [`SKIP`]. A link target is an article title, so "Jordan" there is the
/// country, not a person.
const LINK_TITLES: &[(&str, &str)] = &[
    ("jordan", "JOR"),
    ("chad", "TCD"),
    ("georgia (country)", "GEO"),
];

/// Bundled populated places left out of the lexicon: names shared with
/// other well-known places ("Victoria", Australia; "Tripoli", Lebanon;
/// "Santo Domingo de los Tsáchilas", Ecuador), words ("Male"), and cities
/// whose country is itself contested at this scale.
const CITY_SKIP: &[&str] = &[
    "victoria",
    "kingston",
    "georgetown",
    "santiago",
    "tripoli",
    "la paz",
    "san jose",
    "san josé",
    "san francisco",
    "panama city",
    "santo domingo",
    "sucre",
    "saint john",
    "saint george",
    "male",
    "malé",
    "jerusalem",
    "laayoune",
    "bir lehlou",
];

/// Nouns of an attack: "an attack on *Kyiv*", "strikes against *Iran*".
const ATTACK_NOUNS: &[&str] = &[
    "attack",
    "attacks",
    "strike",
    "strikes",
    "airstrike",
    "airstrikes",
    "assault",
    "raid",
    "raids",
    "offensive",
    "bombing",
    "bombardment",
    "shelling",
];

/// Words that may sit between a locative preposition and the country name.
const LOCATIVE_FILLERS: &[&str] = &[
    "the",
    "northern",
    "southern",
    "eastern",
    "western",
    "central",
    "north",
    "south",
    "east",
    "west",
    "northeastern",
    "northwestern",
    "southeastern",
    "southwestern",
    "northeast",
    "northwest",
    "southeast",
    "southwest",
    "rural",
    "neighbouring",
    "neighboring",
];

/// Words that put the following country in a "where it happened" phrase:
/// prepositions of place, and the verbs of an attack, whose object is where
/// the attack landed ("Israel strikes Iran" happened in Iran).
const LOCATIVE_CUES: &[&str] = &[
    "in",
    "near",
    "off",
    "at",
    "across",
    "outside",
    "inside",
    "throughout",
    "within",
    "around",
    "strike",
    "strikes",
    "struck",
    "attack",
    "attacks",
    "attacked",
    "hit",
    "hits",
    "bomb",
    "bombs",
    "bombed",
    "shell",
    "shells",
    "shelled",
    "invade",
    "invades",
    "invaded",
];

/// A country the resolver can place, with its bundled centroid.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedCountry {
    pub name: String,
    pub iso_a3: String,
    pub lat: f64,
    pub lon: f64,
}

/// The outcome of resolving one item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Resolution<'a> {
    /// One country clearly wins.
    Country(&'a ResolvedCountry),
    /// The item is about a real place the bundled geometry does not have
    /// (lowercase label, e.g. "gibraltar").
    Unplaceable(&'a str),
    /// Two or more candidates share the top score.
    Tied,
    /// The item names no country at all.
    NoCountry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Country(u16),
    Unplaceable(u16),
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Name,
    Demonym,
    /// A Natural Earth populated place, standing for its country.
    City,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    target: Target,
    kind: Kind,
}

/// One place token found in a text.
#[derive(Debug, Clone, Copy)]
struct Mention {
    target: Target,
    kind: Kind,
    locative: bool,
    /// "X-flagged": a flag state, not a location.
    flagged: bool,
    /// Joined to the previous mention by only "and", "the" or a comma, as
    /// in "Peru and Chile sign ...": a coordinated subject.
    coordinated: bool,
}

/// Evidence collected for one candidate.
#[derive(Debug, Clone, Copy, Default)]
struct Evidence {
    /// Weight of the strongest mention in the sentence.
    best_mention: u32,
    /// How many times the sentence names it, in any form.
    text_mentions: u32,
    /// Whether the sentence names it (by name) in a locative phrase.
    locative: bool,
    /// Whether a wiki link in the item names it.
    linked: bool,
    /// How many of the item's topics name it.
    topic_count: u32,
    /// Whether a topic carries its demonym ("Mexican drug war").
    topic_demonym: bool,
}

impl Evidence {
    /// The item-evidence score (step 2). Topic names are not in it: they
    /// decide in step 1, before any score is compared.
    fn score(&self) -> u32 {
        let mut s = self.best_mention;
        if self.text_mentions >= 2 {
            s += W_REPEATED;
        }
        if self.linked {
            s += W_LINKED;
        }
        // Only for a country no topic names: "2026 Iranian strikes on Oman"
        // already counted Iran as a topic name elsewhere in the filing.
        if self.topic_demonym && self.topic_count == 0 {
            s += W_TOPIC_DEMONYM;
        }
        s
    }
}

impl Mention {
    fn weight(&self) -> u32 {
        match self.kind {
            Kind::Name | Kind::City if self.locative => W_NAME + W_LOCATIVE,
            Kind::Name => W_NAME,
            // A city outside a locative phrase is usually the government or
            // the people ("Beijing says"), like a demonym.
            Kind::Demonym | Kind::City => W_DEMONYM,
        }
    }
}

/// Lowercase word tokens of `text`, and whether a comma separated each token
/// from a capitalised word before it ("Gomel, Belarus"; not "In a
/// statement, Germany ..."). A possessive "'s" is dropped, so that "the UN's
/// Sudan envoy" never reads as Natural Earth's "S. Sudan".
fn tokenize(text: &str) -> (Vec<String>, Vec<bool>) {
    let mut words = Vec::new();
    let mut comma_before = Vec::new();
    let mut comma = false;
    // Whether the last finished word started with an uppercase letter.
    let mut last_capital = false;
    let mut cur = String::new();
    let mut cur_capital = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_alphanumeric() {
            if cur.is_empty() {
                cur_capital = ch.is_uppercase();
            }
            cur.extend(ch.to_lowercase());
        } else {
            let possessive = matches!(ch, '\'' | '\u{2019}') && !cur.is_empty() && {
                let mut ahead = chars.clone();
                matches!(ahead.next(), Some('s' | 'S'))
                    && !ahead.next().is_some_and(char::is_alphanumeric)
            };
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
                comma_before.push(comma);
                comma = false;
                last_capital = cur_capital;
            }
            if possessive {
                chars.next();
            }
            if ch == ',' && last_capital {
                comma = true;
            }
        }
    }
    if !cur.is_empty() {
        words.push(cur);
        comma_before.push(comma);
    }
    (words, comma_before)
}

/// The country lexicon and resolution policy. Build once and share.
pub struct CountryResolver {
    countries: Vec<ResolvedCountry>,
    /// Labels of [`Target::Unplaceable`] places: [`UNPLACEABLE`] first, then
    /// the countries of bundled cities that have no country geometry.
    unplaceable: Vec<String>,
    by_window: HashMap<Vec<String>, Entry>,
    link_titles: HashMap<String, u16>,
    max_words: usize,
}

impl CountryResolver {
    /// Build the lexicon over the given Natural Earth countries and
    /// populated places.
    pub fn new(index: &CountryIndex, cities: &CityIndex) -> Self {
        let mut countries = Vec::new();
        let mut by_iso: HashMap<String, u16> = HashMap::new();
        for (info, (lon, lat)) in index.iter_with_centroid() {
            let Ok(idx) = u16::try_from(countries.len()) else {
                break;
            };
            countries.push(ResolvedCountry {
                name: info.name.clone(),
                iso_a3: info.iso_a3.clone(),
                lat,
                lon,
            });
            by_iso.entry(info.iso_a3.clone()).or_insert(idx);
        }

        let mut unplaceable: Vec<String> = UNPLACEABLE
            .iter()
            .map(|spellings| spellings[0].to_owned())
            .collect();
        let mut by_window: HashMap<Vec<String>, Entry> = HashMap::new();
        let mut max_words = 1usize;
        let mut insert = |spelling: &str, entry: Entry| {
            let (words, _) = tokenize(spelling);
            if words.is_empty() {
                return;
            }
            max_words = max_words.max(words.len());
            by_window.insert(words, entry);
        };
        // Later inserts override earlier ones: cities, then country names,
        // aliases and demonyms, then unplaceables, and the skip list last of
        // all. So "Djibouti" and "Luxembourg" are the countries.
        for city in cities.iter() {
            let spellings = std::iter::once(&city.name).chain(&city.alt_names);
            if spellings
                .clone()
                .any(|n| CITY_SKIP.contains(&tokenize(n).0.join(" ").as_str()))
            {
                continue;
            }
            let target = match by_iso.get(&city.iso_a3) {
                Some(&idx) => Target::Country(idx),
                None => {
                    let label = city.country_name.to_lowercase();
                    let pos = match unplaceable.iter().position(|l| *l == label) {
                        Some(p) => p,
                        None => {
                            unplaceable.push(label);
                            unplaceable.len() - 1
                        }
                    };
                    Target::Unplaceable(u16::try_from(pos).expect("short table"))
                }
            };
            // Natural Earth carries a few truncated alternate names ("H" for
            // Hanoi); a spelling of under three letters is never a city here.
            for n in spellings.filter(|n| n.chars().filter(|c| c.is_alphanumeric()).count() >= 3) {
                insert(
                    n,
                    Entry {
                        target,
                        kind: Kind::City,
                    },
                );
            }
        }
        for (i, c) in countries.iter().enumerate() {
            let idx = u16::try_from(i).expect("bounded above");
            let entry = Entry {
                target: Target::Country(idx),
                kind: Kind::Name,
            };
            insert(&c.name, entry);
        }
        for (alias, iso) in ALIASES {
            if let Some(&idx) = by_iso.get(*iso) {
                let entry = Entry {
                    target: Target::Country(idx),
                    kind: Kind::Name,
                };
                insert(alias, entry);
            }
        }
        for (demonym, iso) in DEMONYMS {
            if let Some(&idx) = by_iso.get(*iso) {
                let entry = Entry {
                    target: Target::Country(idx),
                    kind: Kind::Demonym,
                };
                insert(demonym, entry);
                if !demonym.ends_with('s') && !demonym.ends_with("ese") {
                    insert(&format!("{demonym}s"), entry);
                }
            }
        }
        for (i, spellings) in UNPLACEABLE.iter().enumerate() {
            let idx = u16::try_from(i).expect("short table");
            for s in *spellings {
                let entry = Entry {
                    target: Target::Unplaceable(idx),
                    kind: Kind::Name,
                };
                insert(s, entry);
            }
        }
        for s in SKIP {
            let entry = Entry {
                target: Target::Skip,
                kind: Kind::Name,
            };
            insert(s, entry);
        }
        let link_titles = LINK_TITLES
            .iter()
            .filter_map(|(title, iso)| Some(((*title).to_owned(), *by_iso.get(*iso)?)))
            .collect();
        Self {
            countries,
            unplaceable,
            by_window,
            link_titles,
            max_words,
        }
    }

    /// Build over the bundled Natural Earth countries and populated places.
    pub fn bundled() -> Result<Self, geo_utils::GeoError> {
        Ok(Self::new(
            &CountryIndex::from_geojson_str(chatter::NE_COUNTRIES)?,
            &CityIndex::from_geojson_str(chatter::NE_PLACES)?,
        ))
    }

    /// Every place token in `text`, left to right, longest window first.
    fn scan(&self, text: &str, out: &mut Vec<Mention>) {
        let trimmed = text.trim().to_lowercase();
        if let Some(&idx) = self.link_titles.get(&trimmed) {
            out.push(Mention {
                target: Target::Country(idx),
                kind: Kind::Name,
                locative: false,
                flagged: false,
                coordinated: false,
            });
            return;
        }
        let (words, comma_before) = tokenize(text);
        // End of the previous country match, so that a comma list of
        // countries ("with Germany, the Czech Republic, and ...") is not read
        // as the "City, Region, Country" chain the comma rule is for. A city
        // before the comma ("Havana, Cuba") is that chain, so it is not
        // recorded here.
        let mut prev_end = usize::MAX;
        // End of the previous place match of any kind.
        let mut last_end: Option<usize> = None;
        let mut i = 0;
        while i < words.len() {
            let longest = self.max_words.min(words.len() - i);
            let hit = (1..=longest)
                .rev()
                .find_map(|len| self.by_window.get(&words[i..i + len]).map(|e| (*e, len)));
            let Some((entry, len)) = hit else {
                i += 1;
                continue;
            };
            if entry.target != Target::Skip {
                let mut j = i;
                while j > 0 && LOCATIVE_FILLERS.contains(&words[j - 1].as_str()) {
                    j -= 1;
                }
                let before = |k: usize| j.checked_sub(k).map(|x| words[x].as_str());
                let locative = (comma_before[j] && prev_end != j)
                    || before(1).is_some_and(|w| LOCATIVE_CUES.contains(&w))
                    || (matches!(before(1), Some("on" | "against"))
                        && before(2).is_some_and(|w| ATTACK_NOUNS.contains(&w)));
                let flagged = words.get(i + len).is_some_and(|w| w == "flagged");
                let coordinated = last_end.is_some_and(|e| {
                    let gap = &words[e..i];
                    (gap.is_empty() && comma_before[i])
                        || (!gap.is_empty() && gap.iter().all(|w| w == "and" || w == "the"))
                });
                out.push(Mention {
                    target: entry.target,
                    kind: entry.kind,
                    locative,
                    flagged,
                    coordinated,
                });
                last_end = Some(i + len);
                if entry.kind != Kind::City {
                    prev_end = i + len;
                }
            }
            i += len;
        }
    }

    /// Resolve one item from its topics (`topic_targets`, or the topic names
    /// when there are no targets), its sentence, and its link targets.
    pub fn resolve(
        &self,
        topics: &[String],
        topic_targets: &[String],
        text: &str,
        link_targets: &[String],
    ) -> Resolution<'_> {
        let topic_strings = if topic_targets.is_empty() {
            topics
        } else {
            topic_targets
        };
        let cands = self.evidence(topic_strings, text, link_targets);

        // Step 1: the countries the topics name, if any.
        let top = cands.iter().map(|(_, e)| e.topic_count).max().unwrap_or(0);
        if top > 0 {
            let leaders: Vec<&(Target, Evidence)> =
                cands.iter().filter(|(_, e)| e.topic_count == top).collect();
            if let [(leader, lead_ev)] = leaders.as_slice() {
                // The filing says which story; a locative phrase naming
                // another country of the same filing says where it happened.
                if lead_ev.locative {
                    return self.outcome(*leader);
                }
                let placed: Vec<Target> = cands
                    .iter()
                    .filter(|(t, e)| t != leader && e.topic_count > 0 && e.locative)
                    .map(|(t, _)| *t)
                    .collect();
                return match placed.as_slice() {
                    [] => self.outcome(*leader),
                    [only] => self.outcome(*only),
                    _ => Resolution::Tied,
                };
            }
            // Several topic countries tie: the item's own evidence decides
            // among them, and only among them.
            let among: Vec<(Target, u32)> = leaders.iter().map(|(t, e)| (*t, e.score())).collect();
            return match unique_max(&among) {
                Some(t) => self.outcome(t),
                None => Resolution::Tied,
            };
        }

        // Step 2: the item's own evidence.
        if cands.is_empty() {
            return Resolution::NoCountry;
        }
        let scored: Vec<(Target, u32)> = cands.iter().map(|(t, e)| (*t, e.score())).collect();
        match unique_max(&scored) {
            Some(t) => self.outcome(t),
            None => Resolution::Tied,
        }
    }

    /// Every candidate place of an item with the evidence for it. A short
    /// vector: an item names a handful of places, so a linear probe beats
    /// hashing.
    fn evidence(
        &self,
        topic_strings: &[String],
        text: &str,
        link_targets: &[String],
    ) -> Vec<(Target, Evidence)> {
        fn slot(v: &mut Vec<(Target, Evidence)>, t: Target) -> &mut Evidence {
            let pos = match v.iter().position(|(x, _)| *x == t) {
                Some(p) => p,
                None => {
                    v.push((t, Evidence::default()));
                    v.len() - 1
                }
            };
            &mut v[pos].1
        }
        let mut out: Vec<(Target, Evidence)> = Vec::new();
        let mut buf = Vec::new();
        self.scan(text, &mut buf);
        // The leading place is the first one named, or every member of a
        // coordinated subject ("Peru and Chile sign ..."), so that word
        // order alone never decides between two parties.
        let mut leading = true;
        for (n, m) in buf.iter().filter(|m| !m.flagged).enumerate() {
            leading &= n == 0 || m.coordinated;
            let w = m.weight() + if leading { W_LEADING } else { 0 };
            let e = slot(&mut out, m.target);
            e.best_mention = e.best_mention.max(w);
            e.text_mentions += 1;
            e.locative |= m.kind != Kind::Demonym && m.locative;
        }
        for link in link_targets {
            buf.clear();
            self.scan(link, &mut buf);
            for m in buf.iter().filter(|m| !m.flagged) {
                slot(&mut out, m.target).linked = true;
            }
        }
        let mut in_this_topic: Vec<Target> = Vec::new();
        for topic in topic_strings {
            buf.clear();
            self.scan(topic, &mut buf);
            in_this_topic.clear();
            for m in buf.iter().filter(|m| !m.flagged) {
                let e = slot(&mut out, m.target);
                match m.kind {
                    // Each topic counts a country it names once.
                    Kind::Name if !in_this_topic.contains(&m.target) => {
                        in_this_topic.push(m.target);
                        e.topic_count += 1;
                    }
                    Kind::Name => {}
                    Kind::Demonym | Kind::City => e.topic_demonym = true,
                }
            }
        }
        out
    }

    /// The item-evidence score of every candidate, for diagnostics (the
    /// `resolve_probe` example prints it). Labels are ISO alpha-3 codes or
    /// unplaceable place names.
    pub fn item_scores(&self, text: &str, link_targets: &[String]) -> Vec<(String, u32)> {
        self.evidence(&[], text, link_targets)
            .into_iter()
            .map(|(t, e)| {
                let label = match t {
                    Target::Country(i) => self.countries[usize::from(i)].iso_a3.clone(),
                    Target::Unplaceable(i) => self.unplaceable[usize::from(i)].clone(),
                    Target::Skip => String::new(),
                };
                (label, e.score())
            })
            .collect()
    }

    fn outcome(&self, t: Target) -> Resolution<'_> {
        match t {
            Target::Country(i) => Resolution::Country(&self.countries[usize::from(i)]),
            Target::Unplaceable(i) => Resolution::Unplaceable(&self.unplaceable[usize::from(i)]),
            Target::Skip => Resolution::NoCountry,
        }
    }
}

/// The target with the strictly highest positive score, if exactly one has it.
fn unique_max(scored: &[(Target, u32)]) -> Option<Target> {
    let top = scored.iter().map(|(_, s)| *s).max().filter(|s| *s > 0)?;
    let mut leaders = scored.iter().filter(|(_, s)| *s == top);
    let (t, _) = leaders.next()?;
    leaders.next().is_none().then_some(*t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r() -> CountryResolver {
        CountryResolver::bundled().unwrap()
    }

    fn iso(res: Resolution<'_>) -> Option<String> {
        match res {
            Resolution::Country(c) => Some(c.iso_a3.clone()),
            _ => None,
        }
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn every_table_entry_resolves_to_a_bundled_country() {
        let idx = CountryIndex::from_geojson_str(chatter::NE_COUNTRIES).unwrap();
        let isos: Vec<String> = idx
            .iter_with_centroid()
            .map(|(c, _)| c.iso_a3.clone())
            .collect();
        for (spelling, iso) in ALIASES.iter().chain(DEMONYMS).chain(LINK_TITLES) {
            assert!(isos.iter().any(|i| i == iso), "{spelling} -> {iso} unknown");
        }
        // An unplaceable spelling must never shadow a bundled country name:
        // it is inserted later, so it would silently unplace that country.
        let names: Vec<Vec<String>> = idx
            .iter_with_centroid()
            .map(|(c, _)| tokenize(&c.name).0)
            .collect();
        for spelling in UNPLACEABLE.iter().flat_map(|s| s.iter()) {
            assert!(
                !names.contains(&tokenize(spelling).0),
                "{spelling} is a bundled country"
            );
        }
        // And no later table shadows an unplaceable's label spelling.
        let res = r();
        for spellings in UNPLACEABLE {
            let (w, _) = tokenize(spellings[0]);
            assert!(
                matches!(
                    res.by_window.get(&w).map(|e| e.target),
                    Some(Target::Unplaceable(_))
                ),
                "{} is shadowed",
                spellings[0]
            );
        }
    }

    #[test]
    fn tokenizer_records_commas() {
        let (w, c) = tokenize("Asansol, West Bengal, India's mine");
        assert_eq!(w, ["asansol", "west", "bengal", "india", "mine"]);
        assert_eq!(c, [false, true, false, true, false]);
        // A comma after a common noun is a clause break, not "City, Country".
        let (w, c) = tokenize("In a statement, Germany says");
        assert_eq!(w, ["in", "a", "statement", "germany", "says"]);
        assert_eq!(c, [false; 5]);
        // A possessive is dropped; a contraction's own letters are kept.
        assert_eq!(
            tokenize("The UN\u{2019}s Sudan envoy").0,
            ["the", "un", "sudan", "envoy"]
        );
        assert_eq!(tokenize("Côte d'Ivoire").0, ["côte", "d", "ivoire"]);
    }

    #[test]
    fn longest_window_wins_and_skip_phrases_consume() {
        let res = r();
        let one = |t: &str| iso(res.resolve(&[], &[], t, &[]));
        assert_eq!(one("Floods hit South Sudan."), Some("SSD".into()));
        assert_eq!(
            one("Clashes in Goma, Democratic Republic of the Congo."),
            Some("COD".into())
        );
        assert_eq!(
            one("A ship is seized in the South China Sea off the Philippines."),
            Some("PHL".into())
        );
        assert_eq!(one("A storm hits New Mexico."), None);
        assert_eq!(one("Belfast, Northern Ireland, votes."), Some("GBR".into()));
        // "UN's Sudan" must not read as Natural Earth's "S. Sudan".
        assert_eq!(one("The UN's Sudan envoy resigns."), Some("SDN".into()));
        // Natural Earth lists a garbled one-letter alternate name ("H") for
        // Hanoi; a speed in km/h must not place an item in Vietnam.
        assert_eq!(
            one("Storm Claudia brings winds of 120 km/h to Portugal."),
            Some("PRT".into())
        );
    }

    #[test]
    fn locative_name_beats_a_leading_demonym() {
        let res = r();
        let one = |t: &str| iso(res.resolve(&[], &[], t, &[]));
        assert_eq!(
            one("Russian drones strike Kharkiv, Ukraine."),
            Some("UKR".into())
        );
        assert_eq!(one("Russian drones strike Ukraine."), Some("UKR".into()));
        assert_eq!(
            one("Pakistan launches airstrikes in Afghanistan."),
            Some("AFG".into())
        );
        // A clause-ending comma does not make the next country a location.
        assert_eq!(
            one("In a statement, Germany condemns attacks in Syria."),
            Some("SYR".into())
        );
    }

    #[test]
    fn equal_evidence_is_left_unresolved() {
        let res = r();
        assert_eq!(
            res.resolve(&[], &[], "Peru and Chile sign a treaty.", &[]),
            Resolution::Tied
        );
        assert_eq!(
            res.resolve(&[], &[], "European ministers meet.", &[]),
            Resolution::NoCountry
        );
    }

    #[test]
    fn link_titles_recover_blocked_country_names() {
        let res = r();
        let t = "Protests are held in Amman.";
        assert_eq!(
            iso(res.resolve(&[], &[], t, &s(&["Amman", "Jordan"]))),
            Some("JOR".into())
        );
        assert_eq!(
            iso(res.resolve(&[], &[], "Rallies in Tbilisi.", &s(&["Georgia (country)"]))),
            Some("GEO".into())
        );
        // In prose the bare token stays ambiguous.
        assert_eq!(
            res.resolve(&[], &[], "Jordan scores twice.", &[]),
            Resolution::NoCountry
        );
    }
}
