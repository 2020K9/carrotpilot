//! The N16 navigation input: the next maneuver as a Valhalla command one-hot
//! plus its distance. Port of carrot's `selfdrive/navigation/helpers.py`
//! (`valhalla_type`, `navigation_input`).

/// Valhalla's command count; the input has one more slot for the distance.
pub const VALHALLA_COMMAND_COUNT: usize = 46;
pub const NAVIGATION_LEN: usize = VALHALLA_COMMAND_COUNT + 1;
/// carrot 2e2c28f3: long highway distances (10-56 km) would push the distance
/// slot (distance / 100) far outside the training range, so a maneuver beyond
/// this is not fed to the model.
pub const MAX_NAVIGATION_DISTANCE_M: f32 = 3000.;

/// Mapbox step type/modifier to the Valhalla enum the model was trained on.
pub fn valhalla_type(maneuver: &str, modifier: &str) -> Option<usize> {
    let sided = match maneuver {
        "depart" => Some((1, 2, 3)),
        "arrive" => Some((4, 5, 6)),
        "on ramp" => Some((17, 18, 19)),
        "off ramp" => Some((20, 20, 21)),
        "fork" => Some((22, 23, 24)),
        "roundabout" | "rotary" | "roundabout turn" => Some((26, 26, 26)),
        "exit roundabout" | "exit rotary" => Some((27, 27, 27)),
        "turn" | "continue" | "new name" | "end of road" => None,
        // Valhalla gives no maneuver at a merge, so the model never saw one; a
        // straight/tollgate notification is not Valhalla 28 either (that is
        // kFerryEnter), carrot 2e2c28f3.
        _ => return None,
    };
    if let Some((straight, right, left)) = sided {
        return Some(if modifier.contains("right") {
            right
        } else if modifier.contains("left") {
            left
        } else {
            straight
        });
    }
    Some(match modifier {
        "straight" => 8,
        "slight right" => 9,
        "right" => 10,
        "sharp right" => 11,
        "uturn" => 13,
        "sharp left" => 14,
        "left" => 15,
        "slight left" => 16,
        _ => 8,
    })
}

/// One maneuver of `navInstruction.allManeuvers`.
pub struct Maneuver<'a> {
    pub distance: f32,
    pub kind: &'a str,
    pub modifier: &'a str,
}

/// The first maneuver ahead (after `traveled` metres since the instruction)
/// that is a turn-like command: its one-hot and distance / 100.
pub fn navigation_input<'a>(
    maneuvers: impl IntoIterator<Item = Maneuver<'a>>,
    traveled: f32,
) -> [f32; NAVIGATION_LEN] {
    let mut navigation = [0.; NAVIGATION_LEN];
    for maneuver in maneuvers {
        let distance = maneuver.distance - traveled;
        if let Some(command) = valhalla_type(maneuver.kind, maneuver.modifier) {
            if command > 6
                && distance.is_finite()
                && (0. ..=MAX_NAVIGATION_DISTANCE_M).contains(&distance)
            {
                navigation[command] = 1.;
                navigation[NAVIGATION_LEN - 1] = distance / 100.;
                break;
            }
        }
    }
    navigation
}

/// K-model Nav's maneuver input (commaai k-model 5ee4d510 `odin.py`, carrot-wip
/// 683732e11): its own Mapbox to Valhalla table, arrivals included, and the
/// distance as ln(1 + m / 100). N16 takes `navigation_input` instead.
#[must_use]
pub fn odin_log_input(kind: &str, modifier: &str, distance: f32) -> [f32; NAVIGATION_LEN] {
    let mut navigation = [0.; NAVIGATION_LEN];
    let command = odin_command(&kind.trim().to_lowercase(), &modifier.trim().to_lowercase());
    if command >= 4 && distance.is_finite() {
        navigation[command] = 1.;
        navigation[NAVIGATION_LEN - 1] = (distance.max(0.) / 100.).ln_1p();
    }
    navigation
}

/// `odin.py` `mapbox_to_odin`; 0 is no command.
fn odin_command(kind: &str, modifier: &str) -> usize {
    // (right, left, straight, any other modifier)
    let (right, left, straight, other) = match kind {
        "turn" | "end of road" | "new name" | "continue" => {
            return match modifier {
                "straight" => 8,
                "slight right" => 9,
                "right" => 10,
                "sharp right" => 11,
                "uturn" => 13,
                "sharp left" => 14,
                "left" => 15,
                "slight left" => 16,
                _ if kind == "new name" => 7,
                _ => 8,
            }
        }
        "exit rotary" | "exit roundabout" => return 27,
        "roundabout" | "rotary" | "roundabout turn" => return 26,
        "on ramp" => (18, 19, 17, 17),
        "off ramp" => (20, 21, 17, 20),
        "fork" => (23, 24, 22, 22),
        "merge" => {
            return match modifier {
                "right" | "slight right" => 37,
                "left" | "slight left" => 38,
                _ => 25,
            }
        }
        "arrive" => {
            return match modifier {
                "right" => 5,
                "left" => 6,
                _ => 4,
            }
        }
        _ => return 0,
    };
    match modifier {
        "right" | "slight right" | "sharp right" => right,
        "left" | "slight left" | "sharp left" => left,
        "straight" => straight,
        _ => other,
    }
}

// carrot helpers.py zero-distance arrival policy for `NavigationInputTracker`:
// the turn direction is kept apart from the confidence in a 0 m distance. A
// maneuver reaching 0 m after a positive countdown keeps its turn input
// (traveled subtraction must not drop it), but a source stuck at 0 m while
// moving (CarPlay 0x2A3 held 0 m for 66 m, 000003a2 seg 36) stops repeating
// "turn now" once the bounded arrival window expires.
const ZERO_DIST_APPROACH_MAX_M: f64 = 60.0;
const ZERO_DIST_APPROACH_MAX_AGE_S: f64 = 5.0;
const ZERO_DIST_FRESH_MAX_M: f64 = 20.0;
const ZERO_DIST_FRESH_MAX_S: f64 = 4.0;
const ZERO_DIST_MAPPED_MAX_M: f64 = 35.0;
const ZERO_DIST_MAPPED_MAX_S: f64 = 6.0;
const ZERO_DIST_STOPPED_MAX_S: f64 = 60.0;
const ZERO_DIST_MOVING_SPEED_MS: f64 = 0.5;
/// right, sharp right: a tight inner-corner arc.
const CITY_RIGHT_TURN_COMMANDS: [usize; 2] = [10, 11];
/// right, sharp right, sharp left, left.
const CITY_TURN_COMMANDS: [usize; 4] = [10, 11, 14, 15];
const CITY_TURN_ZERO_MAX_SPEED_MS: f64 = 60.0 / 3.6;

/// carrot helpers.py `NavigationInputTracker`: the navigation input with a
/// fresh 0 m arrival held briefly, but never a stuck 0 m.
#[derive(Debug)]
pub struct NavigationInputTracker {
    last_time: Option<f64>,
    pos_cmd: Option<usize>,
    pos_dist: Option<f64>,
    pos_time: f64,
    zero_cmd: Option<usize>,
    zero_start_time: Option<f64>,
    zero_moving_s: f64,
    zero_traveled_m: f64,
}

impl Default for NavigationInputTracker {
    fn default() -> Self {
        Self {
            last_time: None,
            pos_cmd: None,
            pos_dist: None,
            pos_time: -1e9,
            zero_cmd: None,
            zero_start_time: None,
            zero_moving_s: 0.,
            zero_traveled_m: 0.,
        }
    }
}

impl NavigationInputTracker {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn clear_zero(&mut self) {
        self.zero_cmd = None;
        self.zero_start_time = None;
        self.zero_moving_s = 0.;
        self.zero_traveled_m = 0.;
    }

    /// `traveled`: metres since the instruction was received; `speed` m/s;
    /// `nav_map_valid`: the model has a fresh route map.
    pub fn update(
        &mut self,
        maneuvers: &[Maneuver<'_>],
        traveled: f64,
        now: f64,
        speed: f64,
        nav_map_valid: bool,
    ) -> [f32; NAVIGATION_LEN] {
        let mut navigation = [0.; NAVIGATION_LEN];
        let speed = if speed.is_finite() { speed.max(0.) } else { 0. };
        let traveled = if traveled.is_finite() {
            traveled.max(0.)
        } else {
            0.
        };
        if self
            .last_time
            .is_some_and(|last| !(0. ..2.).contains(&(now - last)))
        {
            self.reset();
        }
        let dt = self.last_time.map_or(0., |last| now - last);
        self.last_time = Some(now);
        // Only the current instruction can establish an arrival at zero.
        let steps = || {
            maneuvers
                .iter()
                .skip(1)
                .filter(|m| m.distance > 0.)
                .copied()
        };
        let fallback = || navigation_input(steps(), traveled as f32);
        let primary = maneuvers.first();
        let raw = primary.map_or(f64::NAN, |m| f64::from(m.distance));
        let limit = f64::from(MAX_NAVIGATION_DISTANCE_M) + traveled;
        let Some(cmd) = primary
            .and_then(|m| valhalla_type(m.kind, m.modifier))
            .filter(|&cmd| cmd > 6 && (0. ..=limit).contains(&raw))
        else {
            self.reset();
            return fallback();
        };
        if Some(cmd) != self.pos_cmd && Some(cmd) != self.zero_cmd {
            self.pos_cmd = None;
            self.clear_zero();
        }
        let rem = raw - traveled;
        if raw > 0. && rem >= 0. {
            if raw <= ZERO_DIST_APPROACH_MAX_M {
                (self.pos_cmd, self.pos_dist, self.pos_time) = (Some(cmd), Some(raw), now);
            } else {
                self.pos_cmd = None;
            }
            if raw > 2. {
                self.clear_zero();
            }
            navigation[cmd] = 1.;
            navigation[NAVIGATION_LEN - 1] = (rem / 100.) as f32;
            return navigation;
        }
        if !CITY_TURN_COMMANDS.contains(&cmd) {
            let upcoming = fallback();
            if upcoming.iter().any(|&v| v != 0.) {
                self.clear_zero();
                return upcoming;
            }
        }
        // Only keep 0 m when the same maneuver genuinely counted down from a
        // positive distance; a fresh 0 m crossing (0 < raw < traveled) proves
        // the approach by itself.
        let fresh_crossing = 0. < raw && raw <= ZERO_DIST_APPROACH_MAX_M;
        let approached_before = self.pos_cmd == Some(cmd)
            && self.pos_dist.is_some_and(|d| d <= ZERO_DIST_APPROACH_MAX_M)
            && (self.zero_cmd == Some(cmd)
                || (0. ..=ZERO_DIST_APPROACH_MAX_AGE_S).contains(&(now - self.pos_time)));
        if !(fresh_crossing || approached_before) {
            self.clear_zero();
            return fallback();
        }
        let moving = speed >= ZERO_DIST_MOVING_SPEED_MS;
        if self.zero_cmd != Some(cmd) {
            self.zero_cmd = Some(cmd);
            self.zero_start_time = Some(now);
            self.zero_moving_s = if moving { dt } else { 0. };
            self.zero_traveled_m = (traveled - raw).max(0.);
        } else if moving {
            self.zero_moving_s += dt;
            self.zero_traveled_m += speed * dt;
        }
        // A high-speed straight pass-through never keeps emitting a 0 m city turn.
        if CITY_TURN_COMMANDS.contains(&cmd) && speed > CITY_TURN_ZERO_MAX_SPEED_MS {
            return fallback();
        }
        // Tight inner-corner city right turns finish within 20 m; wide left
        // turns and ramps may need up to 35 m with map backing.
        let (max_m, max_moving_s) = if nav_map_valid && !CITY_RIGHT_TURN_COMMANDS.contains(&cmd) {
            (ZERO_DIST_MAPPED_MAX_M, ZERO_DIST_MAPPED_MAX_S)
        } else {
            (ZERO_DIST_FRESH_MAX_M, ZERO_DIST_FRESH_MAX_S)
        };
        let wall_elapsed = self.zero_start_time.map_or(0., |start| now - start);
        if self.zero_traveled_m <= max_m
            && self.zero_moving_s <= max_moving_s
            && (0. ..=ZERO_DIST_STOPPED_MAX_S).contains(&wall_elapsed)
        {
            navigation[cmd] = 1.;
            navigation[NAVIGATION_LEN - 1] = 0.;
            return navigation;
        }
        fallback()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m<'a>(distance: f32, kind: &'a str, modifier: &'a str) -> Maneuver<'a> {
        Maneuver {
            distance,
            kind,
            modifier,
        }
    }

    #[test]
    fn k_model_takes_the_odin_table_and_a_log_distance() {
        let command = |kind, modifier| {
            odin_log_input(kind, modifier, 100.)[..VALHALLA_COMMAND_COUNT]
                .iter()
                .position(|&v| v == 1.)
        };
        for (kind, modifier, expected) in [
            ("turn", "left", Some(15)),
            ("end of road", "sharp right", Some(11)),
            ("new name", "", Some(7)),
            ("continue", "", Some(8)),
            ("on ramp", "slight left", Some(19)),
            ("off ramp", "straight", Some(17)),
            ("off ramp", "", Some(20)),
            ("fork", "slight right", Some(23)),
            ("merge", "left", Some(38)),
            ("merge", "", Some(25)),
            ("exit rotary", "right", Some(27)),
            ("roundabout", "", Some(26)),
            ("arrive", "right", Some(5)),
            ("arrive", "", Some(4)),
            ("depart", "left", None),
            ("notification", "straight", None),
        ] {
            assert_eq!(command(kind, modifier), expected, "{kind} {modifier}");
        }
        let distance = |m| odin_log_input("turn", "left", m)[VALHALLA_COMMAND_COUNT];
        assert!((distance(100.) - 2f32.ln()).abs() < 1e-6);
        assert_eq!(distance(-5.), 0.);
        assert_eq!(
            odin_log_input("turn", "left", f32::NAN),
            [0.; NAVIGATION_LEN]
        );
    }

    #[test]
    fn matches_carrot_helpers() {
        assert_eq!(valhalla_type("turn", "left"), Some(15));
        assert_eq!(valhalla_type("turn", "weird"), Some(8));
        assert_eq!(valhalla_type("off ramp", "slight right"), Some(20));
        assert_eq!(valhalla_type("fork", "left"), Some(24));
        assert_eq!(valhalla_type("merge", "left"), None);
        assert_eq!(valhalla_type("notification", "straight"), None);
        assert_eq!(valhalla_type("unknown", "left"), None);
        // depart/arrive (<= 6) are skipped; a passed maneuver too.
        let input = navigation_input(
            [
                m(50., "depart", "left"),
                m(80., "turn", "right"),
                m(300., "turn", "left"),
            ],
            100.,
        );
        assert_eq!(input[15], 1.);
        assert_eq!(input[10], 0.);
        assert!((input[46] - 2.).abs() < 1e-6);
        assert_eq!(
            navigation_input([m(f32::NAN, "turn", "left")], 0.),
            [0.; NAVIGATION_LEN]
        );
        // carrot 2e2c28f3: nothing beyond 3 km reaches the model.
        assert_eq!(
            navigation_input([m(3500., "turn", "left")], 0.),
            [0.; NAVIGATION_LEN]
        );
        assert_eq!(navigation_input([m(3000., "turn", "left")], 0.)[15], 1.);
    }
}
