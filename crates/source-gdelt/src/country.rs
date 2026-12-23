//! GDELT `sourcecountry` → (ISO 3166-1 alpha-3, representative centroid).
//!
//! The DOC 2.0 `artlist` feed geocodes attention only to the **source
//! country** (the publisher's country), as a full English country name. We
//! resolve that to an ISO-A3 code and an approximate country centroid so the
//! record can be assigned an H3 cell. These records are always emitted at
//! `LocationPrecision::Country`, so the centroid only shades the region — it
//! never renders as a point (docs/DATA_MODEL.md precision contract), which is
//! why an approximate representative point is sufficient and honest.
//!
//! Unknown country names are **not** guessed: the DOC article is kept at
//! `LocationPrecision::Unlocated` (no point, no region) and the fetcher logs
//! the distinct unknown names once per batch at info level. The table is intentionally extensible — add rows as new
//! source countries appear in the wild.

/// A resolved country: ISO-A3 plus a representative interior point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Country {
    pub iso_a3: &'static str,
    pub lat: f64,
    pub lon: f64,
}

/// Resolve a GDELT `sourcecountry` value. Matching is case-insensitive on the
/// trimmed name, and a small alias set covers the common alternate spellings
/// GDELT and callers use ("USA", "UK", "South Korea", …).
pub fn resolve(name: &str) -> Option<Country> {
    let key = name.trim().to_ascii_lowercase();
    let canon = ALIASES
        .iter()
        .find(|(alias, _)| *alias == key)
        .map(|(_, canon)| *canon)
        .unwrap_or(key.as_str());
    TABLE.iter().find(|(n, _)| *n == canon).map(|(_, c)| *c)
}

/// Alternate spelling → canonical lowercase name present in [`TABLE`].
const ALIASES: &[(&str, &str)] = &[
    ("usa", "united states"),
    ("u.s.", "united states"),
    ("u.s.a.", "united states"),
    ("america", "united states"),
    ("united states of america", "united states"),
    ("uk", "united kingdom"),
    ("u.k.", "united kingdom"),
    ("britain", "united kingdom"),
    ("great britain", "united kingdom"),
    ("russian federation", "russia"),
    ("korea, south", "south korea"),
    ("republic of korea", "south korea"),
    ("czech republic", "czechia"),
    ("uae", "united arab emirates"),
];

/// Canonical lowercase country name → resolved country. Centroids are
/// approximate representative interior points (degrees, WGS84). Coverage is a
/// pragmatic global set; extend as needed.
const TABLE: &[(&str, Country)] = &[
    ("united states", c("USA", 39.5, -98.35)),
    ("united kingdom", c("GBR", 54.0, -2.0)),
    ("france", c("FRA", 46.6, 2.2)),
    ("germany", c("DEU", 51.2, 10.4)),
    ("spain", c("ESP", 40.0, -3.7)),
    ("portugal", c("PRT", 39.4, -8.2)),
    ("italy", c("ITA", 42.8, 12.6)),
    ("ireland", c("IRL", 53.2, -8.0)),
    ("netherlands", c("NLD", 52.1, 5.3)),
    ("belgium", c("BEL", 50.6, 4.6)),
    ("switzerland", c("CHE", 46.8, 8.2)),
    ("austria", c("AUT", 47.6, 14.1)),
    ("poland", c("POL", 52.0, 19.0)),
    ("sweden", c("SWE", 62.0, 15.0)),
    ("norway", c("NOR", 64.5, 12.0)),
    ("finland", c("FIN", 64.0, 26.0)),
    ("denmark", c("DNK", 56.0, 9.5)),
    ("greece", c("GRC", 39.1, 21.8)),
    ("ukraine", c("UKR", 48.4, 31.2)),
    ("russia", c("RUS", 61.5, 105.3)),
    ("turkey", c("TUR", 39.0, 35.2)),
    ("egypt", c("EGY", 26.8, 30.8)),
    ("israel", c("ISR", 31.5, 34.9)),
    ("saudi arabia", c("SAU", 24.0, 45.0)),
    ("united arab emirates", c("ARE", 23.9, 54.3)),
    ("iran", c("IRN", 32.4, 53.7)),
    ("iraq", c("IRQ", 33.2, 43.7)),
    ("nigeria", c("NGA", 9.1, 8.7)),
    ("kenya", c("KEN", -0.02, 37.9)),
    ("ethiopia", c("ETH", 9.1, 40.5)),
    ("south africa", c("ZAF", -29.0, 24.0)),
    ("china", c("CHN", 35.9, 104.2)),
    ("japan", c("JPN", 36.2, 138.3)),
    ("south korea", c("KOR", 36.5, 127.8)),
    ("india", c("IND", 22.4, 78.7)),
    ("pakistan", c("PAK", 30.4, 69.3)),
    ("bangladesh", c("BGD", 23.7, 90.4)),
    ("indonesia", c("IDN", -2.5, 118.0)),
    ("philippines", c("PHL", 12.9, 121.8)),
    ("thailand", c("THA", 15.9, 100.9)),
    ("vietnam", c("VNM", 16.0, 107.8)),
    ("malaysia", c("MYS", 4.2, 108.0)),
    ("australia", c("AUS", -25.7, 134.5)),
    ("new zealand", c("NZL", -41.5, 172.8)),
    ("fiji", c("FJI", -17.7, 178.0)),
    ("canada", c("CAN", 56.1, -106.3)),
    ("mexico", c("MEX", 23.6, -102.5)),
    ("brazil", c("BRA", -10.8, -52.9)),
    ("argentina", c("ARG", -38.4, -63.6)),
    ("chile", c("CHL", -35.7, -71.5)),
    ("colombia", c("COL", 4.1, -73.0)),
    ("czechia", c("CZE", 49.8, 15.5)),
];

/// `const` constructor so the table above stays terse and readable.
const fn c(iso_a3: &'static str, lat: f64, lon: f64) -> Country {
    Country { iso_a3, lat, lon }
}

/// GDELT **Events** rows carry a FIPS 10-4 country code (`ActionGeo_CountryCode`)
/// rather than a full name; resolve it to ISO-A3. FIPS codes differ from ISO
/// in ways that bite (FIPS `AU`=Austria, `AS`=Australia; `CH`=China, `SZ`=
/// Switzerland; `CI`=Chile), so this is an explicit table. Unknown codes yield
/// `None` — the caller keeps the row's authoritative lat/lon and leaves
/// `country_iso` empty rather than guessing.
pub fn iso3_from_fips(fips: &str) -> Option<&'static str> {
    let key = fips.trim().to_ascii_uppercase();
    FIPS.binary_search_by(|(f, _)| (*f).cmp(key.as_str()))
        .ok()
        .map(|i| FIPS[i].1)
}

/// FIPS 10-4 → ISO-A3, sorted by FIPS code for a binary search. Built from
/// Natural Earth's `FIPS_10`/`ISO_A3` (`assets/natural_earth`), plus the
/// territories and GDELT-specific codes it lacks (`OD` South Sudan, `RB`
/// Serbia, `WE`/`GZ` the Palestinian territories). A code missing here leaves
/// a record's `country_iso` empty, which hides it from every country view.
const FIPS: &[(&str, &str)] = &[
    ("AA", "ABW"), // Aruba
    ("AC", "ATG"), // Antigua and Barbuda
    ("AE", "ARE"), // United Arab Emirates
    ("AF", "AFG"), // Afghanistan
    ("AG", "DZA"), // Algeria
    ("AJ", "AZE"), // Azerbaijan
    ("AL", "ALB"), // Albania
    ("AM", "ARM"), // Armenia
    ("AN", "AND"), // Andorra
    ("AO", "AGO"), // Angola
    ("AQ", "ASM"), // American Samoa
    ("AR", "ARG"), // Argentina
    ("AS", "AUS"), // Australia
    ("AU", "AUT"), // Austria
    ("AV", "AIA"), // Anguilla
    ("AY", "ATA"), // Antarctica
    ("BA", "BHR"), // Bahrain
    ("BB", "BRB"), // Barbados
    ("BC", "BWA"), // Botswana
    ("BD", "BMU"), // Bermuda
    ("BE", "BEL"), // Belgium
    ("BF", "BHS"), // Bahamas
    ("BG", "BGD"), // Bangladesh
    ("BH", "BLZ"), // Belize
    ("BK", "BIH"), // Bosnia and Herz.
    ("BL", "BOL"), // Bolivia
    ("BM", "MMR"), // Myanmar
    ("BN", "BEN"), // Benin
    ("BO", "BLR"), // Belarus
    ("BP", "SLB"), // Solomon Is.
    ("BR", "BRA"), // Brazil
    ("BT", "BTN"), // Bhutan
    ("BU", "BGR"), // Bulgaria
    ("BX", "BRN"), // Brunei
    ("BY", "BDI"), // Burundi
    ("CA", "CAN"), // Canada
    ("CB", "KHM"), // Cambodia
    ("CD", "TCD"), // Chad
    ("CE", "LKA"), // Sri Lanka
    ("CF", "COG"), // Congo
    ("CG", "COD"), // Dem. Rep. Congo
    ("CH", "CHN"), // China
    ("CI", "CHL"), // Chile
    ("CJ", "CYM"), // Cayman Islands
    ("CM", "CMR"), // Cameroon
    ("CN", "COM"), // Comoros
    ("CO", "COL"), // Colombia
    ("CQ", "MNP"), // Northern Mariana Islands
    ("CS", "CRI"), // Costa Rica
    ("CT", "CAF"), // Central African Rep.
    ("CU", "CUB"), // Cuba
    ("CV", "CPV"), // Cabo Verde
    ("CW", "COK"), // Cook Islands
    ("CY", "CYP"), // Cyprus
    ("DA", "DNK"), // Denmark
    ("DJ", "DJI"), // Djibouti
    ("DO", "DMA"), // Dominica
    ("DR", "DOM"), // Dominican Rep.
    ("EC", "ECU"), // Ecuador
    ("EG", "EGY"), // Egypt
    ("EI", "IRL"), // Ireland
    ("EK", "GNQ"), // Eq. Guinea
    ("EN", "EST"), // Estonia
    ("ER", "ERI"), // Eritrea
    ("ES", "SLV"), // El Salvador
    ("ET", "ETH"), // Ethiopia
    ("EZ", "CZE"), // Czechia
    ("FG", "GUF"), // French Guiana
    ("FI", "FIN"), // Finland
    ("FJ", "FJI"), // Fiji
    ("FK", "FLK"), // Falkland Is.
    ("FM", "FSM"), // Micronesia
    ("FO", "FRO"), // Faroe Islands
    ("FP", "PYF"), // French Polynesia
    ("FR", "FRA"), // France
    ("FS", "ATF"), // Fr. S. Antarctic Lands
    ("GA", "GMB"), // Gambia
    ("GB", "GAB"), // Gabon
    ("GG", "GEO"), // Georgia
    ("GH", "GHA"), // Ghana
    ("GI", "GIB"), // Gibraltar
    ("GJ", "GRD"), // Grenada
    ("GK", "GGY"), // Guernsey
    ("GL", "GRL"), // Greenland
    ("GM", "DEU"), // Germany
    ("GP", "GLP"), // Guadeloupe
    ("GQ", "GUM"), // Guam
    ("GR", "GRC"), // Greece
    ("GT", "GTM"), // Guatemala
    ("GV", "GIN"), // Guinea
    ("GY", "GUY"), // Guyana
    ("GZ", "PSE"), // Gaza Strip
    ("HA", "HTI"), // Haiti
    ("HK", "HKG"), // Hong Kong
    ("HO", "HND"), // Honduras
    ("HR", "HRV"), // Croatia
    ("HU", "HUN"), // Hungary
    ("IC", "ISL"), // Iceland
    ("ID", "IDN"), // Indonesia
    ("IM", "IMN"), // Isle of Man
    ("IN", "IND"), // India
    ("IR", "IRN"), // Iran
    ("IS", "ISR"), // Israel
    ("IT", "ITA"), // Italy
    ("IV", "CIV"), // Côte d'Ivoire
    ("IZ", "IRQ"), // Iraq
    ("JA", "JPN"), // Japan
    ("JE", "JEY"), // Jersey
    ("JM", "JAM"), // Jamaica
    ("JO", "JOR"), // Jordan
    ("KE", "KEN"), // Kenya
    ("KG", "KGZ"), // Kyrgyzstan
    ("KN", "PRK"), // North Korea
    ("KR", "KIR"), // Kiribati
    ("KS", "KOR"), // South Korea
    ("KU", "KWT"), // Kuwait
    ("KV", "KOS"), // Kosovo
    ("KZ", "KAZ"), // Kazakhstan
    ("LA", "LAO"), // Laos
    ("LE", "LBN"), // Lebanon
    ("LG", "LVA"), // Latvia
    ("LH", "LTU"), // Lithuania
    ("LI", "LBR"), // Liberia
    ("LO", "SVK"), // Slovakia
    ("LS", "LIE"), // Liechtenstein
    ("LT", "LSO"), // Lesotho
    ("LU", "LUX"), // Luxembourg
    ("LY", "LBY"), // Libya
    ("MA", "MDG"), // Madagascar
    ("MB", "MTQ"), // Martinique
    ("MC", "MAC"), // Macau
    ("MD", "MDA"), // Moldova
    ("MF", "MYT"), // Mayotte
    ("MG", "MNG"), // Mongolia
    ("MH", "MSR"), // Montserrat
    ("MI", "MWI"), // Malawi
    ("MJ", "MNE"), // Montenegro
    ("MK", "MKD"), // North Macedonia
    ("ML", "MLI"), // Mali
    ("MN", "MCO"), // Monaco
    ("MO", "MAR"), // Morocco
    ("MP", "MUS"), // Mauritius
    ("MR", "MRT"), // Mauritania
    ("MT", "MLT"), // Malta
    ("MU", "OMN"), // Oman
    ("MV", "MDV"), // Maldives
    ("MX", "MEX"), // Mexico
    ("MY", "MYS"), // Malaysia
    ("MZ", "MOZ"), // Mozambique
    ("NC", "NCL"), // New Caledonia
    ("NE", "NIU"), // Niue
    ("NG", "NER"), // Niger
    ("NH", "VUT"), // Vanuatu
    ("NI", "NGA"), // Nigeria
    ("NL", "NLD"), // Netherlands
    ("NO", "NOR"), // Norway
    ("NP", "NPL"), // Nepal
    ("NR", "NRU"), // Nauru
    ("NS", "SUR"), // Suriname
    ("NU", "NIC"), // Nicaragua
    ("NZ", "NZL"), // New Zealand
    ("OD", "SSD"), // South Sudan (GDELT code)
    ("PA", "PRY"), // Paraguay
    ("PC", "PCN"), // Pitcairn
    ("PE", "PER"), // Peru
    ("PK", "PAK"), // Pakistan
    ("PL", "POL"), // Poland
    ("PM", "PAN"), // Panama
    ("PO", "PRT"), // Portugal
    ("PP", "PNG"), // Papua New Guinea
    ("PS", "PLW"), // Palau
    ("PU", "GNB"), // Guinea-Bissau
    ("QA", "QAT"), // Qatar
    ("RB", "SRB"), // Serbia (GDELT code)
    ("RE", "REU"), // Reunion
    ("RI", "SRB"), // Serbia
    ("RM", "MHL"), // Marshall Islands
    ("RO", "ROU"), // Romania
    ("RP", "PHL"), // Philippines
    ("RQ", "PRI"), // Puerto Rico
    ("RS", "RUS"), // Russia
    ("RW", "RWA"), // Rwanda
    ("SA", "SAU"), // Saudi Arabia
    ("SB", "SPM"), // Saint Pierre and Miquelon
    ("SC", "KNA"), // Saint Kitts and Nevis
    ("SE", "SYC"), // Seychelles
    ("SF", "ZAF"), // South Africa
    ("SG", "SEN"), // Senegal
    ("SH", "SHN"), // Saint Helena
    ("SI", "SVN"), // Slovenia
    ("SL", "SLE"), // Sierra Leone
    ("SM", "SMR"), // San Marino
    ("SN", "SGP"), // Singapore
    ("SO", "SOM"), // Somalia
    ("SP", "ESP"), // Spain
    ("ST", "LCA"), // Saint Lucia
    ("SU", "SDN"), // Sudan
    ("SV", "SJM"), // Svalbard
    ("SW", "SWE"), // Sweden
    ("SY", "SYR"), // Syria
    ("SZ", "CHE"), // Switzerland
    ("TD", "TTO"), // Trinidad and Tobago
    ("TH", "THA"), // Thailand
    ("TI", "TJK"), // Tajikistan
    ("TK", "TCA"), // Turks and Caicos
    ("TN", "TON"), // Tonga
    ("TO", "TGO"), // Togo
    ("TP", "STP"), // Sao Tome and Principe
    ("TS", "TUN"), // Tunisia
    ("TT", "TLS"), // Timor-Leste
    ("TU", "TUR"), // Turkey
    ("TV", "TUV"), // Tuvalu
    ("TW", "TWN"), // Taiwan
    ("TX", "TKM"), // Turkmenistan
    ("TZ", "TZA"), // Tanzania
    ("UG", "UGA"), // Uganda
    ("UK", "GBR"), // United Kingdom
    ("UP", "UKR"), // Ukraine
    ("US", "USA"), // United States of America
    ("UV", "BFA"), // Burkina Faso
    ("UY", "URY"), // Uruguay
    ("UZ", "UZB"), // Uzbekistan
    ("VC", "VCT"), // Saint Vincent and the Grenadines
    ("VE", "VEN"), // Venezuela
    ("VI", "VGB"), // British Virgin Islands
    ("VM", "VNM"), // Vietnam
    ("VQ", "VIR"), // US Virgin Islands
    ("VT", "VAT"), // Holy See
    ("WA", "NAM"), // Namibia
    ("WE", "PSE"), // West Bank
    ("WF", "WLF"), // Wallis and Futuna
    ("WI", "ESH"), // W. Sahara
    ("WS", "WSM"), // Samoa
    ("WZ", "SWZ"), // eSwatini
    ("YI", "SRB"), // Serbia and Montenegro (legacy)
    ("YM", "YEM"), // Yemen
    ("ZA", "ZMB"), // Zambia
    ("ZI", "ZWE"), // Zimbabwe
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_names_case_insensitively() {
        let fr = resolve("France").unwrap();
        assert_eq!(fr.iso_a3, "FRA");
        assert_eq!(resolve("  france  ").unwrap().iso_a3, "FRA");
        assert_eq!(resolve("FRANCE").unwrap().iso_a3, "FRA");
    }

    #[test]
    fn resolves_aliases() {
        assert_eq!(resolve("USA").unwrap().iso_a3, "USA");
        assert_eq!(resolve("United States of America").unwrap().iso_a3, "USA");
        assert_eq!(resolve("UK").unwrap().iso_a3, "GBR");
        assert_eq!(resolve("Russian Federation").unwrap().iso_a3, "RUS");
    }

    #[test]
    fn unknown_country_is_none() {
        assert!(resolve("Atlantis").is_none());
        assert!(resolve("").is_none());
    }

    #[test]
    fn every_centroid_is_in_range() {
        for (name, c) in TABLE {
            assert!(
                (-90.0..=90.0).contains(&c.lat) && (-180.0..=180.0).contains(&c.lon),
                "{name} has out-of-range centroid ({}, {})",
                c.lat,
                c.lon
            );
        }
    }

    #[test]
    fn aliases_point_at_real_rows() {
        for (alias, canon) in ALIASES {
            assert!(
                TABLE.iter().any(|(n, _)| n == canon),
                "alias `{alias}` targets missing canonical `{canon}`"
            );
        }
    }

    #[test]
    fn fips_resolves_to_iso3_including_the_tricky_ones() {
        assert_eq!(iso3_from_fips("FR"), Some("FRA"));
        assert_eq!(iso3_from_fips("us"), Some("USA"));
        // FIPS traps: AU/AS and CH/SZ and CI are famously not ISO.
        assert_eq!(iso3_from_fips("AU"), Some("AUT")); // Austria, not Australia
        assert_eq!(iso3_from_fips("AS"), Some("AUS")); // Australia
        assert_eq!(iso3_from_fips("CH"), Some("CHN")); // China, not Switzerland
        assert_eq!(iso3_from_fips("SZ"), Some("CHE")); // Switzerland
        assert_eq!(iso3_from_fips("CI"), Some("CHL")); // Chile
        assert_eq!(iso3_from_fips("ZZ"), None);
    }

    #[test]
    fn the_fips_table_is_sorted_unique_and_well_formed() {
        for pair in FIPS.windows(2) {
            assert!(pair[0].0 < pair[1].0, "unsorted or duplicate: {pair:?}");
        }
        for (fips, iso) in FIPS {
            assert!(fips.len() == 2 && fips.bytes().all(|b| b.is_ascii_uppercase()));
            assert!(iso.len() == 3 && iso.bytes().all(|b| b.is_ascii_uppercase()));
        }
        // Every country the name table knows has a FIPS code too.
        let isos: std::collections::HashSet<&str> = FIPS.iter().map(|(_, iso)| *iso).collect();
        for (name, c) in TABLE {
            assert!(
                isos.contains(c.iso_a3),
                "`{name}` ({}) has no FIPS code",
                c.iso_a3
            );
        }
    }

    #[test]
    fn rarely_covered_countries_resolve() {
        // Measured 2026-12-23: these were among the 95 countries whose GDELT
        // records stored an empty `country_iso` under the old 52-code table.
        for (fips, iso) in [
            ("SY", "SYR"),
            ("VE", "VEN"),
            ("CU", "CUB"),
            ("SU", "SDN"),
            ("AF", "AFG"),
            ("SO", "SOM"),
            ("BM", "MMR"),
            ("HA", "HTI"),
            ("YM", "YEM"),
            // GDELT's own codes and territories Natural Earth 110m lacks.
            ("OD", "SSD"),
            ("RB", "SRB"),
            ("WE", "PSE"),
            ("GZ", "PSE"),
            ("SN", "SGP"),
            ("MT", "MLT"),
            ("HK", "HKG"),
        ] {
            assert_eq!(iso3_from_fips(fips), Some(iso), "{fips}");
        }
    }
}
