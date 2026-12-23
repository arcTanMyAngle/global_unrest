//! The selected place: what it is, what its header says, how to find it, and
//! the queries it owns.
//!
//! A selection is a real place, not a hex wearing a country's name: either a
//! whole country (every record tagged with its ISO code), a city (the map hex
//! it sits in), or an area (one map hex the user clicked). The title always
//! names exactly what the data below it covers.

use std::collections::HashMap;

use chatter::PlaceMatcher;
use core_types::{H3_RESOLUTION, LocationPrecision};
use geo_utils::{CityIndex, CountryIndex};
use storage::{EpochWindow, FamilyHistory, PlaceBriefing, PlaceScope, Reply};

use super::{App, LEDGER_PAGE_SIZE, SECS_PER_DAY};

/// Natural Earth 1:110m populated places (public domain; attribution in README).
const NE_PLACES: &str =
    include_str!("../../../../assets/natural_earth/ne_110m_populated_places_simple.geojson");

/// Search suggestions shown under the box.
pub const SEARCH_LIMIT: usize = 8;

/// Map zoom for a city or area fly-to: degrees of longitude across the view.
const CITY_VIEW_DEG: f64 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceKind {
    Country,
    City,
    Area,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub kind: PlaceKind,
    pub scope: PlaceScope,
    /// Header text. Names what `scope` covers and nothing bigger.
    pub title: String,
    /// One line saying how the place was drawn.
    pub subtitle: String,
    /// Where the popover anchors and the map flies (lon, lat).
    pub anchor: (f64, f64),
    /// The country around a city or area, (name, ISO alpha-3), for the
    /// "all of <country>" step out. `None` for a country or open water.
    pub country: Option<(String, String)>,
    /// Degrees of longitude to frame when flying here.
    pub view_width_deg: f64,
}

impl Place {
    /// The hex this place is, for the map outline. A country has none.
    pub fn cell(&self) -> Option<u64> {
        match self.scope {
            PlaceScope::Cell(cell) => Some(cell),
            PlaceScope::Country(_) => None,
        }
    }

    /// How a search suggestion reads: "Lagos · city in Nigeria".
    pub fn suggestion(&self) -> String {
        match (&self.kind, &self.country) {
            (PlaceKind::Country, _) => format!("{} · country", self.title),
            (PlaceKind::City, Some((country, _))) => {
                let city = self.title.split(',').next().unwrap_or(&self.title);
                format!("{city} · city in {country}")
            }
            _ => self.title.clone(),
        }
    }
}

/// Place names for the search box and for naming a clicked hex: the bundled
/// Natural Earth countries and ~240 cities, through the same matcher chatter
/// uses. Places only; there is no person or account in it to find.
pub struct Gazetteer {
    matcher: PlaceMatcher,
    /// City by the hex it sits in, for naming a clicked area.
    city_by_cell: HashMap<u64, (String, u64)>,
}

impl Gazetteer {
    pub fn new(countries: &CountryIndex) -> anyhow::Result<Self> {
        let cities = CityIndex::from_geojson_str(NE_PLACES)
            .map_err(|e| anyhow::anyhow!("city gazetteer: {e}"))?;
        let mut city_by_cell: HashMap<u64, (String, u64)> = HashMap::new();
        for city in cities.iter() {
            let Ok(cell) = geo_utils::cell_for_latlon(city.lat, city.lon, H3_RESOLUTION) else {
                continue;
            };
            // Two cities in one hex: name it after the bigger one.
            let entry = city_by_cell
                .entry(cell)
                .or_insert_with(|| (city.name.clone(), city.pop_max));
            if city.pop_max > entry.1 {
                *entry = (city.name.clone(), city.pop_max);
            }
        }
        Ok(Self {
            matcher: PlaceMatcher::from_indexes(countries, &cities),
            city_by_cell,
        })
    }

    /// Places matching what was typed, best first.
    pub fn search(&self, countries: &CountryIndex, query: &str, limit: usize) -> Vec<Place> {
        self.matcher
            .search(query, limit)
            .into_iter()
            .filter_map(|p| match p.precision {
                LocationPrecision::Country => country_place(countries, &p.country_iso),
                _ => Some(city_place(countries, &p.name, &p.country_iso, p.lon, p.lat)),
            })
            .collect()
    }

    /// The place a map click lands on: the hex, named after the city inside
    /// it when there is one, else after the country it is in.
    pub fn area(&self, countries: &CountryIndex, cell: u64, click: Option<(f64, f64)>) -> Place {
        let center = geo_utils::cell_center_lonlat(cell).ok();
        let at = click.or(center);
        let country = at
            .and_then(|(lon, lat)| countries.country_at(lon, lat))
            .map(|c| (c.name.clone(), c.iso_a3.clone()));
        let title = match (self.city_by_cell.get(&cell), &country) {
            (Some((city, _)), _) => format!("Area around {city}"),
            (None, Some((name, _))) => format!("Area in {name}"),
            (None, None) => match coast_country(countries, cell) {
                Some(name) => format!("Area off {name}"),
                None => "Open water".to_string(),
            },
        };
        Place {
            kind: PlaceKind::Area,
            scope: PlaceScope::Cell(cell),
            title,
            subtitle: "One map hex, about 110 km across · records located inside it".into(),
            anchor: center.or(click).unwrap_or((0.0, 0.0)),
            country,
            view_width_deg: CITY_VIEW_DEG,
        }
    }

    /// Short name for a hex, for lists such as the top movers: "Paris
    /// area", else the country it is in, else the coast its corners touch
    /// ("United Kingdom (coast)"), else the raw cell key over open water.
    pub fn area_name(&self, countries: &CountryIndex, cell: u64) -> String {
        if let Some((city, _)) = self.city_by_cell.get(&cell) {
            return format!("{city} area");
        }
        geo_utils::cell_center_lonlat(cell)
            .ok()
            .and_then(|(lon, lat)| countries.country_at(lon, lat))
            .map(|c| format!("{} (part)", c.name))
            .or_else(|| coast_country(countries, cell).map(|name| format!("{name} (coast)")))
            .unwrap_or_else(|| format!("cell {cell:#x}"))
    }
}

/// The country most of a sea-centred hex's corners fall in, for a hex whose
/// centre is offshore but whose edge reaches land (the Irish Sea hex around
/// the Isle of Man). Names only where the hex itself reaches; `None` for
/// open water.
fn coast_country(countries: &CountryIndex, cell: u64) -> Option<String> {
    let corners = geo_utils::cell_boundary_lonlat(cell).ok()?;
    let mut tally: Vec<(&str, usize)> = Vec::new();
    for (lon, lat) in corners {
        if let Some(c) = countries.country_at(lon, lat) {
            match tally.iter_mut().find(|(name, _)| *name == c.name) {
                Some((_, n)) => *n += 1,
                None => tally.push((c.name.as_str(), 1)),
            }
        }
    }
    // Ties keep the first corner's country, so the label is stable.
    let mut best: Option<(&str, usize)> = None;
    for (name, n) in tally {
        if best.is_none_or(|(_, b)| n > b) {
            best = Some((name, n));
        }
    }
    best.map(|(name, _)| name.to_owned())
}

/// A whole country by ISO alpha-3, or `None` for a code the bundled
/// geometry does not know.
pub fn country_place(countries: &CountryIndex, iso3: &str) -> Option<Place> {
    let info = countries.find(iso3)?;
    let scope = PlaceScope::country(&info.iso_a3)?;
    let (anchor, width) = countries.view_for_iso_a3(&info.iso_a3)?;
    Some(Place {
        kind: PlaceKind::Country,
        scope,
        title: info.name.clone(),
        subtitle: format!(
            "Whole country · every record tagged {}, from city reports to country-wide ones",
            info.iso_a3
        ),
        anchor,
        country: None,
        view_width_deg: (width * 1.4).clamp(CITY_VIEW_DEG, 140.0),
    })
}

fn city_place(countries: &CountryIndex, name: &str, iso3: &str, lon: f64, lat: f64) -> Place {
    let country = countries
        .find(iso3)
        .map(|c| (c.name.clone(), c.iso_a3.clone()));
    let title = match &country {
        Some((country_name, _)) => format!("{name}, {country_name}"),
        None => name.to_string(),
    };
    let scope = geo_utils::cell_for_latlon(lat, lon, H3_RESOLUTION)
        .map(PlaceScope::Cell)
        // A gazetteer coordinate always has a cell; this is unreachable, and
        // "no cell" must not silently become the unlocated bucket.
        .unwrap_or_else(|_| PlaceScope::Cell(u64::MAX));
    Place {
        kind: PlaceKind::City,
        scope,
        title,
        subtitle: "The map hex around the city, about 110 km across · records located inside it"
            .into(),
        anchor: (lon, lat),
        country,
        view_width_deg: CITY_VIEW_DEG,
    }
}

/// Everything about the selection that is not a cell-only query. Its own
/// struct so the place work stays out of the App's field list.
pub struct PlaceView {
    pub gazetteer: Gazetteer,
    pub selected: Option<Place>,
    pending_briefing: Option<Reply<PlaceBriefing>>,
    pub briefing: Option<PlaceBriefing>,
    pending_history: Option<Reply<FamilyHistory>>,
    pub history: Option<FamilyHistory>,
    /// The search box's text and its current suggestions.
    pub query: String,
    pub suggestions: Vec<Place>,
}

impl PlaceView {
    pub fn new(countries: &CountryIndex) -> anyhow::Result<Self> {
        Ok(Self {
            gazetteer: Gazetteer::new(countries)?,
            selected: None,
            pending_briefing: None,
            briefing: None,
            pending_history: None,
            history: None,
            query: String::new(),
            suggestions: Vec::new(),
        })
    }
}

impl App {
    /// Select a place and fire its queries. `fly` moves the map there (search
    /// and list picks); a map click leaves the view where it is.
    pub fn select_place(&mut self, place: Place, fly: bool) {
        if fly {
            let (lon, lat) = place.anchor;
            self.map.fly_to_width(lon, lat, place.view_width_deg);
        }
        self.region_popover = true;
        self.selected_cell = place.cell();
        self.detail = None;
        self.region_history.clear();
        self.history_span = None;
        self.ledger = None;
        self.ledger_offset = 0;
        self.place.briefing = None;
        self.place.history = None;
        self.place.selected = Some(place);
        if let Some(window) = self.current_window() {
            self.fire_region_queries(window);
        }
    }

    /// Step out from a city or area to the whole country around it.
    pub fn widen_to_country(&mut self) {
        let iso = self
            .place
            .selected
            .as_ref()
            .and_then(|p| p.country.as_ref())
            .map(|(_, iso)| iso.clone());
        if let Some(place) = iso.and_then(|iso| country_place(&self.countries, &iso)) {
            self.select_place(place, true);
        }
    }

    /// Recompute suggestions for the search box's current text.
    pub fn refresh_place_suggestions(&mut self) {
        self.place.suggestions =
            self.place
                .gazetteer
                .search(&self.countries, &self.place.query, SEARCH_LIMIT);
    }

    /// Fire every place-scoped inspector query (docs/VISUALIZATION.md V2
    /// item 7, plus the briefing). All go through `Reply<T>` like every
    /// other query: the UI thread polls them per frame and never blocks.
    pub(super) fn fire_region_queries(&mut self, window: EpochWindow) {
        let Some(scope) = self.place.selected.as_ref().map(|p| p.scope.clone()) else {
            return;
        };
        self.pending_detail = Some(self.store.region_detail(scope.clone(), window));
        self.place.pending_briefing = Some(self.store.place_briefing(scope.clone(), window));
        // History ends at the window end, so scrubbing back in time shows the
        // baseline as it stood then rather than as it stands now.
        self.place.pending_history = Some(self.store.family_history(scope.clone(), window.1));
        if let PlaceScope::Cell(cell) = scope {
            let span_start =
                window.1 - i64::from(analytics::weights::BASELINE_WINDOW_DAYS) * SECS_PER_DAY;
            self.history_span = Some((span_start, window.1));
            self.pending_history = Some(self.store.region_history(cell, window.1));
        }
        self.pending_ledger =
            Some(
                self.store
                    .region_events(scope, window, self.ledger_offset, LEDGER_PAGE_SIZE),
            );
    }

    /// Jump the ledger to a new page offset and re-query just that page.
    pub fn set_ledger_offset(&mut self, offset: usize) {
        self.ledger_offset = offset;
        let scope = self.place.selected.as_ref().map(|p| p.scope.clone());
        if let (Some(scope), Some(window)) = (scope, self.current_window()) {
            self.pending_ledger =
                Some(
                    self.store
                        .region_events(scope, window, self.ledger_offset, LEDGER_PAGE_SIZE),
                );
        }
    }

    /// Land the briefing and family-history replies.
    pub(super) fn poll_place(&mut self) {
        if let Some(reply) = &self.place.pending_briefing
            && let Some(result) = reply.try_take()
        {
            self.place.pending_briefing = None;
            match result {
                Ok(b) => self.place.briefing = Some(b),
                Err(e) => tracing::error!("place briefing query: {e}"),
            }
        }
        if let Some(reply) = &self.place.pending_history
            && let Some(result) = reply.try_take()
        {
            self.place.pending_history = None;
            match result {
                Ok(h) => self.place.history = Some(h),
                Err(e) => tracing::error!("family history query: {e}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> (CountryIndex, Gazetteer) {
        let countries = CountryIndex::from_geojson_str(super::super::NE_COUNTRIES).unwrap();
        let gazetteer = Gazetteer::new(&countries).unwrap();
        (countries, gazetteer)
    }

    #[test]
    fn searching_a_country_selects_the_whole_country() {
        let (countries, g) = index();
        let hits = g.search(&countries, "france", SEARCH_LIMIT);
        let france = &hits[0];
        assert_eq!(france.kind, PlaceKind::Country);
        assert_eq!(france.scope, PlaceScope::Country("FRA".into()));
        assert_eq!(france.title, "France");
        assert_eq!(france.cell(), None);
        assert_eq!(france.suggestion(), "France · country");
    }

    #[test]
    fn searching_a_city_selects_its_hex_and_says_so() {
        let (countries, g) = index();
        let lagos = &g.search(&countries, "Lagos", SEARCH_LIMIT)[0];
        assert_eq!(lagos.kind, PlaceKind::City);
        assert_eq!(lagos.title, "Lagos, Nigeria");
        assert_eq!(lagos.suggestion(), "Lagos · city in Nigeria");
        let cell = lagos.cell().expect("a city is a hex");
        assert_eq!(
            Some(cell),
            geo_utils::cell_for_latlon(lagos.anchor.1, lagos.anchor.0, H3_RESOLUTION).ok()
        );
        assert_eq!(lagos.country.as_ref().unwrap().1, "NGA");
    }

    #[test]
    fn a_clicked_hex_is_named_for_what_it_is() {
        let (countries, g) = index();
        // Paris's hex is the area around Paris, not "France".
        let paris = geo_utils::cell_for_latlon(48.8566, 2.3522, H3_RESOLUTION).unwrap();
        let area = g.area(&countries, paris, Some((2.3522, 48.8566)));
        assert_eq!(area.kind, PlaceKind::Area);
        assert_eq!(area.title, "Area around Paris");
        assert_eq!(area.country.as_ref().unwrap().1, "FRA");
        // A rural hex in central France names the country, as an area.
        let rural = geo_utils::cell_for_latlon(46.6, 2.5, H3_RESOLUTION).unwrap();
        assert_eq!(g.area(&countries, rural, None).title, "Area in France");
        assert_eq!(g.area_name(&countries, rural), "France (part)");
        assert_eq!(g.area_name(&countries, paris), "Paris area");
        // Mid-Atlantic.
        let sea = geo_utils::cell_for_latlon(30.0, -40.0, H3_RESOLUTION).unwrap();
        let open = g.area(&countries, sea, None);
        assert_eq!(open.title, "Open water");
        assert!(open.country.is_none());
        assert_eq!(g.area_name(&countries, sea), format!("cell {sea:#x}"));
    }

    #[test]
    fn a_hex_centred_offshore_is_named_for_the_coast_it_reaches() {
        let (countries, g) = index();
        // Seen live as a top mover labelled "cell 0x831950fffffffff": the
        // Irish Sea hex around the Isle of Man, whose corners reach Britain.
        let cell = 0x0831_950f_ffff_ffff_u64;
        let (lon, lat) = geo_utils::cell_center_lonlat(cell).unwrap();
        assert!(countries.country_at(lon, lat).is_none(), "centre is at sea");
        assert_eq!(g.area_name(&countries, cell), "United Kingdom (coast)");
        assert_eq!(
            g.area(&countries, cell, None).title,
            "Area off United Kingdom"
        );
    }
}
