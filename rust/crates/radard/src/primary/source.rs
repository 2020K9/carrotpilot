use super::{constants::*, VisionMatch};
use crate::point::Point;

pub(crate) fn scc_points(points: &[Point], mode: i32) -> impl Iterator<Item = &Point> {
    points.iter().filter(move |point| {
        point.source == "scc"
            && point.d_rel > 0.2
            && mode > -2
            && mode != 1
            && (mode != 2 || point.v_lead < LOW_SPEED_SCC_MAX_VLEAD_MPS)
    })
}

pub fn primary_points(points: &[Point], mode: i32) -> Vec<Point> {
    if mode <= -2 {
        return Vec::new();
    }
    let front = points
        .iter()
        .filter(|point| point.source == "frontRadar" && point.d_rel > 0.2);
    let scc = scc_points(points, mode);
    if mode <= 0 {
        scc.cloned().collect()
    } else if mode == 1 {
        front.cloned().collect()
    } else {
        front.chain(scc).cloned().collect()
    }
}

pub fn dpath_primary(points: &[Point], mode: i32) -> Vec<Point> {
    primary_points(points, if mode == 3 { 1 } else { mode })
}

pub fn dpath_fallback(points: &[Point], mode: i32) -> Vec<Point> {
    if mode <= 0 {
        return primary_points(points, mode);
    }
    let scc: std::collections::HashSet<_> =
        scc_points(points, mode).map(|point| point.track_id).collect();
    points
        .iter()
        .filter(|point| point.source != "scc" || scc.contains(&point.track_id))
        .cloned()
        .collect()
}

pub fn unconditional_scc(points: &[Point]) -> Option<VisionMatch> {
    let point = points
        .iter()
        .filter(|point| point.source == "scc" && point.measured && point.d_rel > 0.2)
        .min_by(|left, right| left.d_rel.total_cmp(&right.d_rel))?;
    Some(VisionMatch {
        point: Point {
            y_rel: 0.,
            yv_rel: 0.,
            ..point.clone()
        },
        probability: 0.,
        score: 1.,
        d_path: 0.,
    })
}

pub fn stationary_source_rank(point: &Point) -> u8 {
    if point.source == "frontRadar" {
        0
    } else if point.corner() {
        1
    } else if point.source == "scc" {
        2
    } else {
        3
    }
}

pub fn position_continuous(previous: &Point, previous_time: f64, point: &Point, now: f64) -> bool {
    let dt = now - previous_time;
    if !(0. ..=0.25).contains(&dt) {
        return false;
    }
    (point.d_rel - (previous.d_rel + previous.v_rel * dt)).abs()
        <= STATIONARY_LONGITUDINAL_CONTINUITY_M
        && (point.y_rel - (previous.y_rel + previous.yv_rel * dt)).abs()
            <= STATIONARY_LATERAL_CONTINUITY_M
}

#[cfg(test)]
mod tests {
    use super::{dpath_fallback, dpath_primary, primary_points, Point};
    use crate::point::TrackId;

    #[test]
    fn source_modes_preserve_front_priority_scc_speed_gate_and_fallback_order() {
        let point = |source: &str, id, d_rel, v_lead| Point {
            source: source.into(),
            track_id: TrackId(id),
            d_rel,
            v_lead,
            ..Point::default()
        };
        let points = [
            point("scc", 1, 10., 5.),
            point("cornerLeft", 2, 8., 0.),
            point("frontRadar", 3, 20., 4.),
            point("scc", 4, 8., 4.),
            point("frontRadar", 5, 0.2, 1.),
            point("scc", 6, 0.2, 1.),
        ];
        let ids = |points: Vec<Point>| {
            points
                .iter()
                .map(|point| point.track_id.0)
                .collect::<Vec<_>>()
        };
        assert!(primary_points(&points, -2).is_empty());
        for mode in [-1, 0] {
            assert_eq!(ids(dpath_primary(&points, mode)), [1, 4]);
            assert_eq!(ids(dpath_fallback(&points, mode)), [1, 4]);
        }
        assert_eq!(ids(primary_points(&points, 1)), [3]);
        assert_eq!(ids(primary_points(&points, 2)), [3, 4]);
        assert_eq!(ids(primary_points(&points, 3)), [3, 1, 4]);
        assert_eq!(ids(dpath_primary(&points, 3)), [3]);
        assert_eq!(ids(dpath_fallback(&points, 1)), [2, 3, 5]);
        assert_eq!(ids(dpath_fallback(&points, 2)), [2, 3, 4, 5]);
        assert_eq!(ids(dpath_fallback(&points, 3)), [1, 2, 3, 4, 5]);
    }
}
