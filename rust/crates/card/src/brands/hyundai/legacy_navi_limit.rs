//! Classic-CAN cluster AUTO green display (`NaviLimitDisplay`, carrot
//! 17106c5a25 / merge 9592428764).
//!
//! Shows the stock navigation limit the way the stock cluster does:
//!   driver set speed == road limit  -> AUTO and the number are green
//!                                      (LFAHDA_MFC HDA_Active=1, HDA_VSetReq=limit)
//!   held at the limit by a camera   -> only AUTO is green (SCC11 Navi_SCC_Camera_Act=2)
//!   otherwise                       -> white (SCC11 Navi_SCC_Camera_Act=1)
//! `Navi_SCC_Camera_Act` None keeps the radar value untouched. Off by default;
//! classic CAN camera SCC with openpilot longitudinal and km/h only.

use super::parser_inputs::{Channel, Inputs};

/// `_cluster_road_limit`: the road limit the cluster may show. 0 when the
/// cached stock inputs are too old, the frames are not the compatible layout,
/// or the limit is unusable.
pub fn fresh_road_limit(
    nav_ts: u64,
    nav_len: usize,
    scc_ts: u64,
    scc_len: usize,
    now: u64,
    limit: f64,
) -> i64 {
    if nav_ts > 0
        && now >= nav_ts
        && now - nav_ts < 2_000_000_000
        && nav_len == 8
        && scc_ts > 0
        && now >= scc_ts
        && now - scc_ts <= 200_000_000
        && scc_len == 8
        && limit > 0.
        && limit < 255.
    {
        limit.trunc() as i64
    } else {
        0
    }
}

/// `_cluster_road_limit(pt, cam, speed_limit)`: fresh Navi_HU (2 s) and
/// SCC11 (200 ms) frames, both the 8-byte layout, on the classic CAN buses.
pub fn cluster_road_limit(inputs: &Inputs, now: u64, limit: f64) -> i64 {
    let nav_ts = inputs.stamp(Channel::Pt, "Navi_HU");
    let nav_len = inputs.pt.raw.get(&0x544).map_or(0, Vec::len);
    let scc_ts = inputs.stamp(Channel::Cam, "SCC11");
    let scc_len = inputs.cam.raw.get(&0x420).map_or(0, Vec::len);
    fresh_road_limit(nav_ts, nav_len, scc_ts, scc_len, now, limit)
}

/// What `navi_limit_display(enabled, CS, hud_control, set_speed)` reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct DisplayInput {
    pub enabled: bool,
    pub can_valid: bool,
    pub can_timeout: bool,
    pub cruise_available: bool,
    /// Live SCC11 `Navi_SCC_Camera_Act`; None when SCC11 was not received.
    pub camera_act: Option<f64>,
    pub is_metric: bool,
    /// Driver set speed in cluster units (`CS.speedcam_v_cruise`).
    pub driver_set: f64,
    /// Speed sent to the cluster (`set_speed_in_units`).
    pub shown: f64,
    pub speed_limit: f64,
    pub speed_limit_distance: f64,
    /// `CS.out.vEgoCluster` (m/s).
    pub v_ego_cluster: f64,
    pub active_carrot: i16,
}

#[derive(Default)]
pub struct NaviLimit {
    /// `navi_road_limit` from `cluster_road_limit`.
    pub road_limit: i64,
    /// `navi_limit_holding`: AUTO is green because the camera holds the car.
    pub holding: bool,
}

impl NaviLimit {
    /// Returns (HDA set speed for LFAHDA_MFC, SCC11 Navi_SCC_Camera_Act).
    /// None keeps the radar's own value.
    pub fn display(&mut self, i: &DisplayInput) -> (i64, Option<i64>) {
        let camera_act = matches!(i.camera_act, Some(v) if v == 1. || v == 2.);
        if !i.enabled
            || !i.can_valid
            || i.can_timeout
            || !i.cruise_available
            || !camera_act
            || !i.is_metric
            || self.road_limit <= 0
            || !(i.driver_set > 0. && i.driver_set < 255.)
        {
            self.holding = false;
            return (0, None);
        }

        let limit = self.road_limit;
        // Python int(round(x)): halves go to the even integer.
        let driver_set = i.driver_set.round_ties_even() as i64;
        let shown = i.shown.round_ties_even() as i64;
        if driver_set == limit && shown == limit {
            self.holding = false;
            return (limit, Some(1));
        }

        let camera =
            (i.speed_limit > 0. && i.speed_limit_distance > 0.) || matches!(i.active_carrot, 3 | 4);
        // A lead holding us below the limit stays white. The on/off thresholds
        // differ so the colour does not blink.
        let margin = if self.holding { 5. } else { 2. };
        self.holding = camera
            && limit - 1 <= shown
            && shown < driver_set
            && i.v_ego_cluster * 3.6 >= shown as f64 - margin;
        (0, Some(if self.holding { 2 } else { 1 }))
    }
}

#[cfg(test)]
mod tests {
    use super::{fresh_road_limit, DisplayInput, NaviLimit};

    const KPH_TO_MS: f64 = 1. / 3.6;

    struct CarState {
        limit: i64,
        driver_set: f64,
        speed: f64,
        camera: bool,
        radar_act: Option<f64>,
        is_metric: bool,
        can_valid: bool,
        available: bool,
        active_carrot: i16,
        navi: NaviLimit,
    }

    impl CarState {
        fn new() -> Self {
            Self {
                limit: 70,
                driver_set: 82.,
                speed: 80.,
                camera: true,
                radar_act: Some(1.),
                is_metric: true,
                can_valid: true,
                available: true,
                active_carrot: 0,
                navi: NaviLimit {
                    road_limit: 70,
                    holding: false,
                },
            }
        }
        fn display(&mut self, shown: f64, enabled: bool) -> (i64, Option<i64>) {
            let input = DisplayInput {
                enabled,
                can_valid: self.can_valid,
                can_timeout: false,
                cruise_available: self.available,
                camera_act: self.radar_act,
                is_metric: self.is_metric,
                driver_set: self.driver_set,
                shown,
                speed_limit: if self.camera { self.limit as f64 } else { 0. },
                speed_limit_distance: if self.camera { 300. } else { 0. },
                v_ego_cluster: self.speed * KPH_TO_MS,
                active_carrot: self.active_carrot,
            };
            self.navi.display(&input)
        }
    }

    #[test]
    fn set_speed_at_limit_turns_both_green() {
        for limit in [70, 80, 100, 110] {
            let mut cs = CarState::new();
            cs.limit = limit;
            cs.navi.road_limit = limit;
            cs.driver_set = limit as f64;
            cs.speed = (limit - 20) as f64;
            cs.camera = false;
            assert_eq!(cs.display(limit as f64, true), (limit, Some(1)), "{limit}");
        }
    }

    #[test]
    fn other_set_speed_without_camera_stays_white() {
        for driver_set in [79., 81., 82., 90.] {
            let mut cs = CarState::new();
            cs.limit = 80;
            cs.navi.road_limit = 80;
            cs.driver_set = driver_set;
            cs.speed = driver_set;
            cs.camera = false;
            assert_eq!(cs.display(driver_set, true), (0, Some(1)), "{driver_set}");
        }
    }

    #[test]
    fn camera_slowdown_turns_only_auto_green_then_returns_to_white() {
        // Kona EV log: set 82, limit 70; shown falls 82 -> 70 and returns to 82.
        let mut cs = CarState::new();
        assert_eq!(cs.display(82., true), (0, Some(1)));
        for (shown, speed) in [(81., 82.), (77., 82.), (73., 80.), (70., 78.), (70., 70.)] {
            cs.speed = speed;
            assert_eq!(cs.display(shown, true), (0, Some(2)), "{shown} {speed}");
        }
        assert_eq!(cs.display(82., true), (0, Some(1)));
    }

    #[test]
    fn option_off_applies_on_the_next_frame_and_on_again_clears_hysteresis() {
        // controller_legacy reads NaviLimitDisplay every frame and passes it
        // as `enabled`. Off keeps the radar's SCC11 value (None) and clears
        // the holding state, so turning it back on starts fresh.
        let mut cs = CarState::new();
        assert_eq!(cs.display(70., true), (0, Some(2)));
        assert!(cs.navi.holding);
        assert_eq!(cs.display(70., false), (0, None));
        assert!(!cs.navi.holding);
        cs.speed = 66.5;
        // Fresh 2 km/h margin in white instead of the old 5 km/h holding one.
        assert_eq!(cs.display(70., true), (0, Some(1)));
        // The road limit stays cached while off, so on returns immediately.
        cs.speed = 80.;
        assert_eq!(cs.display(70., true), (0, Some(2)));
    }

    #[test]
    fn slower_lead_during_camera_slowdown_is_white_with_hysteresis() {
        let mut cs = CarState::new();
        cs.speed = 67.;
        assert_eq!(cs.display(70., true), (0, Some(1)));
        cs.speed = 68.5;
        assert_eq!(cs.display(70., true), (0, Some(2)));
        cs.speed = 66.;
        assert_eq!(cs.display(70., true), (0, Some(2)));
        cs.speed = 64.;
        assert_eq!(cs.display(70., true), (0, Some(1)));
    }

    #[test]
    fn radar_value_is_kept_when_not_applicable() {
        // road limit 0: option off or no stock navigation limit.
        let mut cs = CarState::new();
        cs.driver_set = 70.;
        cs.navi.road_limit = 0;
        cs.navi.holding = true;
        assert_eq!(cs.display(70., true), (0, None));
        assert!(!cs.navi.holding);

        // radar's AUTO is not shown.
        let mut cs = CarState::new();
        cs.driver_set = 70.;
        cs.radar_act = Some(0.);
        cs.navi.holding = true;
        assert_eq!(cs.display(70., true), (0, None));
        assert!(!cs.navi.holding);

        // mph
        let mut cs = CarState::new();
        cs.driver_set = 70.;
        cs.is_metric = false;
        cs.navi.holding = true;
        assert_eq!(cs.display(70., true), (0, None));
        assert!(!cs.navi.holding);
    }

    #[test]
    fn radar_value_is_kept_when_disengaged_or_without_scc11() {
        let mut cs = CarState::new();
        cs.driver_set = 70.;
        assert_eq!(cs.display(70., false), (0, None));
        let mut cs = CarState::new();
        cs.driver_set = 70.;
        cs.radar_act = None;
        assert_eq!(cs.display(70., true), (0, None));
    }

    #[test]
    fn invalid_or_reserved_status_returns_to_stock() {
        let mut cs = CarState::new();
        cs.radar_act = Some(3.);
        assert_eq!(cs.display(70., true), (0, None));
        cs.radar_act = Some(1.);
        assert_eq!(cs.display(70., true), (0, Some(2)));
        cs.can_valid = false;
        assert_eq!(cs.display(70., true), (0, None));
        assert!(!cs.navi.holding);
    }

    #[test]
    fn cruise_not_available_keeps_radar_value() {
        let mut cs = CarState::new();
        cs.driver_set = 82.;
        cs.speed = 80.;
        assert_eq!(cs.display(70., true), (0, Some(2)));
        cs.available = false;
        assert_eq!(cs.display(70., true), (0, None));
        assert!(!cs.navi.holding);
    }

    #[test]
    fn only_fresh_display_inputs() {
        let now = 5_000_000_000u64;
        let cases: [(i64, i64, usize, i64); 7] = [
            (0, 0, 8, 80),
            (1_999_999_999, 200_000_000, 8, 80),
            (2_000_000_000, 0, 8, 0),
            (-1, 0, 8, 0),
            (0, -1, 8, 0),
            (0, 200_000_001, 8, 0),
            (0, 0, 4, 0),
        ];
        for (nav_age, scc_age, dlc, expected) in cases {
            // -1 is a stamp in the future (clock jump), never fresh.
            let nav_ts = if nav_age < 0 {
                now + 1
            } else {
                now - nav_age as u64
            };
            let scc_ts = if scc_age < 0 {
                now + 1
            } else {
                now - scc_age as u64
            };
            let got = fresh_road_limit(nav_ts, dlc, scc_ts, 8, now, 80.);
            assert_eq!(got, expected, "{nav_age} {scc_age} {dlc}");
        }
        for value in [0., 255.] {
            assert_eq!(fresh_road_limit(now, 8, now, 8, now, value), 0);
        }
        // No SCC11 timestamp at all.
        assert_eq!(fresh_road_limit(now, 8, 0, 8, now, 80.), 0);
    }
}
