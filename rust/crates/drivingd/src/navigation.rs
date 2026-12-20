//! N16 navigation input for eGPU and Jetlink models: carrot's
//! `map_client.MapInput` `navigation` half. Subscribed only while such a
//! graph is connected: navInstructionCarrot is invalid without a route and
//! must not join modeld's ordinary input checks.
use crate::Error;
use openpilot_cereal::log_capnp::event;
use openpilot_mapsd::output::{changed_image, DEMAND_PATH, MAP_BYTES};
use openpilot_messaging::{runtime::SubMaster, state::Options as SubscriberOptions};
use openpilot_modeld::navigation::{
    navigation_input, odin_log_input, Maneuver, NAVIGATION_LEN,
};
use openpilot_params::Params;
use std::time::Duration;

/// `NavModelCommand`: 1 sends the next maneuver (the original input), 2 the
/// NOO input v0 (`crate::noo`, only for models trained on it), otherwise
/// the command half stays zero and only the map (mapsd) carries the route.
/// Replays of 117 held-out drives: N16 reads the 47 floats as noise (each
/// command moves the plan 1-3 deg, left and right alike), and nav turns at 4 s
/// went 3.92 -> 3.60 m with desire and 4.11 -> 3.81 m without once zeroed.
const COMMAND_PARAM: &str = "NavModelCommand";

#[derive(Default)]
pub struct NavigationInput {
    subscriber: Option<SubMaster>,
    demand_at: f64,
    params: Option<Params>,
    mode: i64,
}

impl NavigationInput {
    fn read_mode(&mut self) -> i64 {
        if self.params.is_none() {
            self.params = Params::for_runtime().ok();
        }
        self.params
            .as_ref()
            .and_then(|params| params.get(COMMAND_PARAM).ok().flatten())
            .and_then(|value| String::from_utf8_lossy(&value).trim().parse().ok())
            .filter(|mode| (1..=2).contains(mode))
            .unwrap_or(0)
    }

    /// The `NavModelCommand` last read (0 before the first navigation frame).
    pub fn mode(&self) -> i64 {
        self.mode
    }
}

impl NavigationInput {
    /// Zeros unless `wanted` and a fresh (< 2 s) valid instruction exists;
    /// with `NavModelCommand` 2 the NOO vector `noo` gives it instead.
    pub fn update(
        &mut self,
        wanted: bool,
        speed: f64,
        noo: impl FnOnce() -> [f32; NAVIGATION_LEN],
    ) -> Result<[f32; NAVIGATION_LEN], Error> {
        if !wanted {
            self.subscriber = None;
            return Ok([0.; NAVIGATION_LEN]);
        }
        let now = crate::clock::monotonic();
        if now - self.demand_at >= 1. {
            self.demand_at = now;
            let _ = std::fs::write(DEMAND_PATH, b"1");
            self.mode = self.read_mode();
        }
        if self.mode == 2 {
            self.subscriber = None;
            return Ok(noo());
        }
        if self.mode != 1 {
            self.subscriber = None;
            return Ok([0.; NAVIGATION_LEN]);
        }
        let subscriber = match &mut self.subscriber {
            Some(subscriber) => subscriber,
            None => self.subscriber.insert(SubMaster::for_runtime(
                &["navInstructionCarrot"],
                SubscriberOptions::default(),
            )?),
        };
        subscriber.update(Duration::ZERO)?;
        let topic = subscriber.state.topic("navInstructionCarrot")?;
        let age = now - topic.receive_time;
        if !topic.seen || !topic.valid || !(0. ..2.).contains(&age) {
            return Ok([0.; NAVIGATION_LEN]);
        }
        let event::Which::NavInstructionCarrot(instruction) = topic.event()?.which()? else {
            return Ok([0.; NAVIGATION_LEN]);
        };
        let maneuvers = instruction?.get_all_maneuvers()?;
        let mut owned = Vec::with_capacity(maneuvers.len() as usize);
        for maneuver in maneuvers.iter() {
            owned.push((
                maneuver.get_distance(),
                maneuver.get_type()?.to_str().unwrap_or("").to_owned(),
                maneuver.get_modifier()?.to_str().unwrap_or("").to_owned(),
            ));
        }
        let traveled = (speed.max(0.) * age) as f32;
        Ok(navigation_input(
            owned.iter().map(|(distance, kind, modifier)| Maneuver {
                distance: *distance,
                kind,
                modifier,
            }),
            traveled,
        ))
    }
}

/// K-model Nav's route: mapsd's map and the next maneuver, for the internal
/// model only (carrot-wip 683732e11). Without a fresh map or instruction both
/// are zeros, never the last ones. `NavModelCommand` is N16's and not read.
pub struct RouteInput {
    subscriber: Option<SubMaster>,
    demand_at: f64,
    map: Vec<u8>,
    render: Option<u64>,
    /// The map has not been written to the model yet.
    changed: bool,
    pub command: [f32; NAVIGATION_LEN],
}

impl Default for RouteInput {
    fn default() -> Self {
        Self {
            subscriber: None,
            demand_at: 0.,
            map: vec![0; MAP_BYTES],
            render: Some(0),
            changed: true,
            command: [0.; NAVIGATION_LEN],
        }
    }
}

impl RouteInput {
    /// `wanted`: the internal model drives, so mapsd should draw for it.
    pub fn update(&mut self, wanted: bool) {
        if !wanted {
            self.subscriber = None;
            self.clear();
            return;
        }
        let now = crate::clock::monotonic();
        if now - self.demand_at >= 1. {
            self.demand_at = now;
            let _ = std::fs::write(DEMAND_PATH, b"1");
        }
        let Ok(Some(command)) = self.instruction(now) else {
            self.clear();
            return;
        };
        if let Some(map) = changed_image(&mut self.render, (now * 1e9) as u64) {
            self.map = map;
            self.changed = true;
        }
        self.command = if self.live() {
            command
        } else {
            [0.; NAVIGATION_LEN]
        };
    }

    /// A route map reaches the model (`changed_image` leaves stamp 0 for none).
    #[must_use]
    pub fn live(&self) -> bool {
        self.render != Some(0)
    }

    /// The map when the model does not have it yet.
    pub fn take_map(&mut self) -> Option<&[u8]> {
        std::mem::take(&mut self.changed).then_some(&self.map[..])
    }

    /// The model's buffers were cleared: hand the map over again.
    pub fn resend(&mut self) {
        self.changed = true;
    }

    fn clear(&mut self) {
        if self.live() {
            self.map.fill(0);
            self.changed = true;
        }
        self.render = Some(0);
        self.command = [0.; NAVIGATION_LEN];
    }

    fn instruction(&mut self, now: f64) -> Result<Option<[f32; NAVIGATION_LEN]>, Error> {
        let subscriber = match &mut self.subscriber {
            Some(subscriber) => subscriber,
            None => self.subscriber.insert(SubMaster::for_runtime(
                &["navInstructionCarrot"],
                SubscriberOptions::default(),
            )?),
        };
        subscriber.update(Duration::ZERO)?;
        let topic = subscriber.state.topic("navInstructionCarrot")?;
        if !topic.seen || !topic.valid || !(0. ..2.).contains(&(now - topic.receive_time)) {
            return Ok(None);
        }
        let event::Which::NavInstructionCarrot(instruction) = topic.event()?.which()? else {
            return Ok(None);
        };
        let instruction = instruction?;
        Ok(Some(odin_log_input(
            instruction.get_maneuver_type()?.to_str().unwrap_or(""),
            instruction.get_maneuver_modifier()?.to_str().unwrap_or(""),
            instruction.get_maneuver_distance(),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::{RouteInput, NAVIGATION_LEN};

    #[test]
    fn a_lost_route_blanks_the_map_once_and_a_reset_hands_it_over_again() {
        let mut route = RouteInput::default();
        assert!(!route.live());
        assert!(route
            .take_map()
            .is_some_and(|map| map.iter().all(|&v| v == 0)));
        assert!(route.take_map().is_none());
        // As after a fresh render.
        (route.render, route.command[15]) = (Some(7), 1.);
        route.map.fill(255);
        assert!(route.live());
        route.clear();
        assert!(!route.live());
        assert_eq!(route.command, [0.; NAVIGATION_LEN]);
        assert!(route
            .take_map()
            .is_some_and(|map| map.iter().all(|&v| v == 0)));
        route.clear();
        assert!(route.take_map().is_none());
        route.resend();
        assert!(route.take_map().is_some());
    }
}
