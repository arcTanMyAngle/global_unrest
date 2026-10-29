//! Gleditsch–Ward numeric country id → ISO 3166-1 alpha-3, for UCDP's `gwid`
//! (API) / `country_id` (CSV) column.
//!
//! UCDP GED rows carry the country as a numeric Gleditsch–Ward code plus a
//! free-text name. The numeric code is the stable key, so we resolve it
//! directly instead of name-matching. The table covers the sovereign-state
//! codes GED 26.x actually uses, plus the de-facto states it codes with an
//! ISO equivalent. Codes with no ISO 3166-1 alpha-3 at all (colonial
//! entities such as 265 East Germany or 347 Kosovo) resolve to `None` — the
//! caller keeps the row's authoritative lat/lon and leaves `country_iso`
//! empty rather than guessing, the same policy as the ACLED numeric-iso path
//! (`source-acled::iso3`).

/// Resolve a Gleditsch–Ward numeric code to its ISO 3166-1 alpha-3 code.
pub fn alpha3(gwid: u16) -> Option<&'static str> {
    TABLE
        .binary_search_by_key(&gwid, |(n, _)| *n)
        .ok()
        .map(|i| TABLE[i].1)
}

/// (Gleditsch–Ward, ISO 3166-1 alpha-3) pairs, ascending by Gleditsch–Ward
/// code (binary-searched — the order is load-bearing and enforced by a
/// test).
const TABLE: &[(u16, &str)] = &[
    (2, "USA"),
    (20, "CAN"),
    (40, "CUB"),
    (41, "HTI"),
    (42, "DOM"),
    (51, "JAM"),
    (52, "TTO"),
    (53, "BRB"),
    (54, "DMA"),
    (55, "GRD"),
    (56, "LCA"),
    (57, "VCT"),
    (58, "ATG"),
    (60, "KNA"),
    (70, "MEX"),
    (80, "BLZ"),
    (90, "GTM"),
    (91, "HND"),
    (92, "SLV"),
    (93, "NIC"),
    (94, "CRI"),
    (95, "PAN"),
    (100, "COL"),
    (101, "VEN"),
    (110, "GUY"),
    (115, "SUR"),
    (130, "ECU"),
    (135, "PER"),
    (140, "BRA"),
    (145, "BOL"),
    (150, "PRY"),
    (155, "CHL"),
    (160, "ARG"),
    (165, "URY"),
    (200, "GBR"),
    (205, "IRL"),
    (210, "NLD"),
    (211, "BEL"),
    (212, "LUX"),
    (220, "FRA"),
    (221, "MCO"),
    (223, "LIE"),
    (225, "CHE"),
    (230, "ESP"),
    (232, "AND"),
    (235, "PRT"),
    (240, "DEU"),
    (245, "DEU"),
    (255, "DEU"),
    (265, "DEU"),
    (290, "POL"),
    (305, "AUT"),
    (310, "HUN"),
    (315, "CZE"),
    (316, "CZE"),
    (317, "SVK"),
    (325, "ITA"),
    (327, "VAT"),
    (331, "SMR"),
    (338, "MLT"),
    (339, "ALB"),
    (340, "SRB"),
    (341, "MNE"),
    (343, "MKD"),
    (344, "HRV"),
    (345, "SRB"),
    (346, "BIH"),
    (350, "GRC"),
    (352, "CYP"),
    (355, "BGR"),
    (360, "ROU"),
    (365, "RUS"),
    (366, "EST"),
    (367, "LVA"),
    (368, "LTU"),
    (369, "UKR"),
    (370, "BLR"),
    (371, "ARM"),
    (372, "GEO"),
    (373, "AZE"),
    (375, "FIN"),
    (380, "SWE"),
    (385, "NOR"),
    (390, "DNK"),
    (395, "ISL"),
    (402, "CPV"),
    (403, "STP"),
    (404, "GNB"),
    (411, "GNQ"),
    (420, "GMB"),
    (432, "MLI"),
    (433, "SEN"),
    (434, "BEN"),
    (435, "MRT"),
    (436, "NER"),
    (437, "CIV"),
    (438, "GIN"),
    (439, "BFA"),
    (440, "LBR"),
    (441, "SLE"),
    (450, "GHA"),
    (452, "GHA"),
    (461, "TGO"),
    (471, "CMR"),
    (475, "NGA"),
    (481, "GAB"),
    (482, "CAF"),
    (483, "TCD"),
    (484, "COG"),
    (490, "COD"),
    (500, "UGA"),
    (501, "KEN"),
    (510, "TZA"),
    (511, "TZA"),
    (516, "BDI"),
    (517, "RWA"),
    (520, "SOM"),
    (522, "DJI"),
    (530, "ETH"),
    (531, "ERI"),
    (540, "AGO"),
    (541, "MOZ"),
    (551, "ZMB"),
    (552, "ZWE"),
    (553, "MWI"),
    (560, "ZAF"),
    (565, "NAM"),
    (570, "LSO"),
    (571, "BWA"),
    (572, "SWZ"),
    (580, "MDG"),
    (581, "COM"),
    (590, "MUS"),
    (591, "SYC"),
    (600, "MAR"),
    (615, "DZA"),
    (616, "TUN"),
    (620, "LBY"),
    (625, "SDN"),
    (626, "SSD"),
    (630, "IRN"),
    (640, "TUR"),
    (645, "IRQ"),
    (651, "EGY"),
    (652, "SYR"),
    (660, "LBN"),
    (663, "JOR"),
    (666, "ISR"),
    (667, "PSE"),
    (670, "SAU"),
    (678, "YEM"),
    (679, "YEM"),
    (680, "YEM"),
    (690, "KWT"),
    (692, "BHR"),
    (694, "QAT"),
    (696, "ARE"),
    (698, "OMN"),
    (700, "AFG"),
    (701, "TKM"),
    (702, "TJK"),
    (703, "KGZ"),
    (704, "UZB"),
    (705, "KAZ"),
    (710, "CHN"),
    (712, "MNG"),
    (713, "TWN"),
    (730, "PRK"),
    (731, "PRK"),
    (732, "KOR"),
    (740, "JPN"),
    (750, "IND"),
    (760, "BTN"),
    (770, "PAK"),
    (771, "BGD"),
    (775, "MMR"),
    (780, "LKA"),
    (781, "MDV"),
    (790, "NPL"),
    (800, "THA"),
    (811, "KHM"),
    (812, "LAO"),
    (816, "VNM"),
    (817, "VNM"),
    (820, "MYS"),
    (830, "SGP"),
    (835, "BRN"),
    (840, "PHL"),
    (850, "IDN"),
    (860, "TLS"),
    (900, "AUS"),
    (910, "PNG"),
    (920, "NZL"),
    (935, "VUT"),
    (940, "SLB"),
    (946, "KIR"),
    (947, "TUV"),
    (950, "FJI"),
    (955, "TON"),
    (970, "NRU"),
    (983, "MHL"),
    (986, "PLW"),
    (987, "FSM"),
    (990, "WSM"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_strictly_ascending() {
        // Binary search depends on it.
        for w in TABLE.windows(2) {
            assert!(w[0].0 < w[1].0, "{:?} !< {:?}", w[0], w[1]);
        }
        for (_, a3) in TABLE {
            assert_eq!(a3.len(), 3);
            assert!(a3.bytes().all(|b| b.is_ascii_uppercase()));
        }
    }

    #[test]
    fn known_codes_resolve() {
        assert_eq!(alpha3(490), Some("COD")); // DR Congo — the M10 gap case
        assert_eq!(alpha3(365), Some("RUS"));
        assert_eq!(alpha3(710), Some("CHN"));
        assert_eq!(alpha3(700), Some("AFG"));
        assert_eq!(alpha3(625), Some("SDN"));
        assert_eq!(alpha3(626), Some("SSD")); // South Sudan, from 2011
        assert_eq!(alpha3(775), Some("MMR")); // Myanmar
        assert_eq!(alpha3(436), Some("NER")); // Niger — the Sahel gap case
        assert_eq!(alpha3(432), Some("MLI")); // Mali — the Sahel gap case
    }

    #[test]
    fn historical_codes_resolve_to_their_iso_heir() {
        // GED codes historical states (East Germany, South Yemen, the two
        // Vietnams) for events before their dissolution; the ISO code of the
        // successor keeps the region label rather than dropping the row.
        assert_eq!(alpha3(265), Some("DEU"));
        assert_eq!(alpha3(679), Some("YEM"));
        assert_eq!(alpha3(817), Some("VNM"));
    }

    #[test]
    fn codes_with_no_iso_equivalent_resolve_none() {
        // No Gleditsch–Ward 1, and no entry outside the table at all.
        assert_eq!(alpha3(0), None);
        assert_eq!(alpha3(1), None);
        assert_eq!(alpha3(999), None);
        assert_eq!(alpha3(u16::MAX), None);
    }
}
