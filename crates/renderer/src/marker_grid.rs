//! A fixed lon/lat bucket index over marker points, built once per marker
//! set so panning and hovering touch only the points near the screen instead
//! of all of them (up to the 100k marker cap).
//!
//! Buckets are 2° square on a 180 × 90 grid. Coordinates outside ±180°/±90°
//! clamp into the edge buckets, so a range query always returns a superset
//! of the points inside it; callers apply the exact test.

const CELL_DEG: f64 = 2.0;
const COLS: usize = 180;
const ROWS: usize = 90;
const BUCKETS: usize = COLS * ROWS;

#[derive(Default)]
pub(crate) struct MarkerGrid {
    /// Bucket `b` holds `order[starts[b]..starts[b + 1]]`, point indices in
    /// ascending order. Both are empty for an empty point set.
    starts: Vec<u32>,
    order: Vec<u32>,
}

fn col(lon: f64) -> usize {
    // `f64::max` drops a NaN, so a bad coordinate lands in bucket 0 rather
    // than panicking; the `as` cast saturates +inf to usize::MAX.
    (((lon + 180.0) / CELL_DEG).floor().max(0.0) as usize).min(COLS - 1)
}

fn row(lat: f64) -> usize {
    (((lat + 90.0) / CELL_DEG).floor().max(0.0) as usize).min(ROWS - 1)
}

impl MarkerGrid {
    pub(crate) fn new(coords: impl Iterator<Item = (f64, f64)>) -> Self {
        let buckets: Vec<u32> = coords
            .map(|(lon, lat)| (row(lat) * COLS + col(lon)) as u32)
            .collect();
        if buckets.is_empty() {
            return Self::default();
        }
        let mut starts = vec![0u32; BUCKETS + 1];
        for &b in &buckets {
            starts[b as usize + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }
        let mut next = starts.clone();
        let mut order = vec![0u32; buckets.len()];
        for (i, &b) in buckets.iter().enumerate() {
            let slot = &mut next[b as usize];
            order[*slot as usize] = i as u32;
            *slot += 1;
        }
        Self { starts, order }
    }

    /// Number of buckets a lon/lat box touches, for choosing between a
    /// bucket walk and a plain linear pass.
    pub(crate) fn span(lon: (f64, f64), lat: (f64, f64)) -> usize {
        (col(lon.1) + 1).saturating_sub(col(lon.0)) * (row(lat.1) + 1).saturating_sub(row(lat.0))
    }

    pub(crate) fn bucket_count() -> usize {
        BUCKETS
    }

    /// Calls `f` with every point index whose bucket touches the box
    /// `lon.0..=lon.1` × `lat.0..=lat.1` (a superset of the points inside).
    pub(crate) fn for_each_candidate(
        &self,
        lon: (f64, f64),
        lat: (f64, f64),
        mut f: impl FnMut(usize),
    ) {
        if self.order.is_empty() || lon.0 > lon.1 || lat.0 > lat.1 {
            return;
        }
        let (c0, c1) = (col(lon.0), col(lon.1));
        for r in row(lat.0)..=row(lat.1) {
            let lo = self.starts[r * COLS + c0] as usize;
            let hi = self.starts[r * COLS + c1 + 1] as usize;
            // Buckets of one row are contiguous, so a row's candidates are
            // a single slice.
            for &i in &self.order[lo..hi] {
                f(i as usize);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(g: &MarkerGrid, lon: (f64, f64), lat: (f64, f64)) -> Vec<usize> {
        let mut v = Vec::new();
        g.for_each_candidate(lon, lat, |i| v.push(i));
        v.sort_unstable();
        v
    }

    #[test]
    fn box_query_returns_nearby_points_only() {
        let g = MarkerGrid::new([(2.35, 48.85), (36.82, -1.29), (2.9, 49.5)].into_iter());
        assert_eq!(collect(&g, (1.0, 4.0), (47.0, 50.0)), vec![0, 2]);
        assert_eq!(collect(&g, (30.0, 40.0), (-5.0, 5.0)), vec![1]);
        assert!(collect(&g, (100.0, 110.0), (0.0, 10.0)).is_empty());
        assert_eq!(collect(&g, (-180.0, 180.0), (-90.0, 90.0)), vec![0, 1, 2]);
    }

    #[test]
    fn out_of_range_and_bad_coordinates_clamp_instead_of_panicking() {
        let g = MarkerGrid::new(
            [
                (190.0, 95.0),
                (-200.0, -95.0),
                (f64::NAN, f64::NAN),
                (179.9, 89.9),
            ]
            .into_iter(),
        );
        // The +edge bucket holds the clamped 190°/95° point beside 179.9°.
        assert_eq!(collect(&g, (179.0, 200.0), (89.0, 100.0)), vec![0, 3]);
        assert_eq!(
            collect(&g, (-1e9, f64::INFINITY), (-1e9, 1e9)),
            vec![0, 1, 2, 3]
        );
        // An inverted box is empty, not a wrap-around.
        assert!(collect(&g, (10.0, -10.0), (0.0, 1.0)).is_empty());
    }

    #[test]
    fn empty_grid_allocates_nothing() {
        let g = MarkerGrid::new(std::iter::empty());
        assert!(g.starts.is_empty());
        assert!(collect(&g, (-180.0, 180.0), (-90.0, 90.0)).is_empty());
    }
}
