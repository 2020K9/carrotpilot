use crate::{
    carrot::{self, CarrotPlanner},
    coasting::CruiseCoastingPlan,
    longitudinal_mpc::{LongitudinalMpc, Reference},
    model::Model,
    parameters::Parameters,
    radar::Radar,
    Error,
};
use openpilot_cereal::car_capnp::car_control::actuators::LongControlState;
use openpilot_control_policy::{drive::TIMES, math::interp};
use openpilot_runtime_core::filters::FirstOrderFilter;
use std::path::Path;

mod coasting;
mod target;
mod update;

#[derive(Clone, Copy, Debug, serde::Deserialize)]
pub struct Vehicle {
    pub longitudinal_control: bool,
    pub volkswagen_meb: bool,
    /// carrot `create_tesla_traffic_stop`: Tesla, openpilot longitudinal,
    /// not dashcam-only, CAN_TRAFFIC_STOP.
    pub tesla_traffic_stop: bool,
    /// carrot-wip `CourseSession.for_vehicle`: openpilot longitudinal, not
    /// passive, not notCar (`ModelVSignalDecel`).
    #[serde(default)]
    pub model_course: bool,
}

pub struct Input<'a> {
    pub carrot: carrot::Input<'a>,
    pub enabled: bool,
    pub experimental: bool,
    pub control_state: LongControlState,
    pub force_deceleration: bool,
    pub desired_curvature: f64,
    pub curvature: f64,
    pub coasting_checks: bool,
    pub navigation_seen: bool,
    /// carState fields and `teslaTrafficControl` for the stop-line constraint.
    pub tesla: crate::tesla_traffic_stop::Car,
    /// The same stop-line sample from the NOO model (`nooAux`, drivingd
    /// `noo_aux.rs`) with this carState, when drivingd publishes one.
    pub noo: Option<crate::tesla_traffic_stop::Car>,
    /// `carControl.longActive` and all checks of carState, carControl,
    /// selfdriveState, controlsState and modelV2.
    pub long_active_checks: bool,
    /// carState `logMonoTime`-domain now (boot time ns).
    pub boot_ns: u64,
    /// carControl.longActive, all checks of the six topics and the radarState /
    /// carState timestamp spread within 150 ms (queue follow admission).
    pub queue_checks: bool,
    /// carControl.longActive, all checks of carState / carControl / radarState
    /// and the radarState / carState timestamp spread within 150 ms
    /// (ajouatom b28a989aa `moving_lead_enabled`).
    pub moving_lead_checks: bool,
}

pub struct LongitudinalPlanner {
    vehicle: Vehicle,
    pub mpc: LongitudinalMpc,
    pub fcw: bool,
    dt: f64,
    pub desired_acceleration: f64,
    desired_speed: FirstOrderFilter,
    pub target_acceleration: f64,
    pub base_acceleration: f64,
    pub target_speed: f64,
    pub target_jerk: f64,
    pub should_stop: bool,
    pub lead_preview: f64,
    pub preview_action_time: f64,
    pub preview_acceleration: f64,
    track_ids: [i32; 2],
    pub track_frames: [u64; 2],
    pub speed_trajectory: [f64; 17],
    pub accel_trajectory: [f64; 17],
    pub jerk_trajectory: [f64; 17],
    pub cluster_ratio: f64,
    reset_decel_timer: u64,
    reset_decel_start: f64,
    pub cruise_kph: f64,
    coasting: CruiseCoastingPlan,
    pub coasting_percent: i32,
    coasting_param_time: f64,
    pub coasting_target: f64,
    since_standstill: f64,
    signal_constraints: crate::signal::longitudinal::Constraints,
    pub(crate) model_course: Option<crate::signal::course::Session>,
    /// `ModelVSignalDecel` lowered the target this cycle.
    pub model_course_active: bool,
    tesla_stop: Option<crate::tesla_traffic_stop::TeslaTrafficStop>,
    /// The stop-line decision the MPC and the stop hold follow: Tesla CAN, or
    /// the NOO model on other cars with NooSignalStop 1.
    pub stop_line_decision: Option<crate::tesla_traffic_stop::Decision>,
    noo_stop: crate::noo_signal_stop::NooSignalStop,
    /// The NOO sample and decision of this cycle (`nooStop`), `None` when off.
    pub noo: Option<(
        crate::tesla_traffic_stop::Car,
        crate::tesla_traffic_stop::Decision,
    )>,
    tesla_blended: bool,
    /// Kova controller (Param ControlMode 2), None in Rust mode.
    pub kova: Option<crate::kova::Kova>,
    /// The queue-follow rolling gap relief of this frame (m; 0 none).
    pub(crate) rolling_relief: f64,
    /// carrot-wip `lead_margin.LeadMargin`: same-lane radar follow trim.
    pub(crate) lead_margin: crate::lead_margin::LeadMargin,
    /// Frame counter for the stopped-cruise-off ControlMode re-read.
    pub(crate) kova_sync_frame: u64,
    queue_follow: crate::queue_follow::QueueFollow,
}

impl LongitudinalPlanner {
    pub fn load(
        vehicle: Vehicle,
        directory: &Path,
        speed: f64,
        acceleration: f64,
        dt: f64,
    ) -> Result<Self, Error> {
        let tesla_stop = vehicle
            .tesla_traffic_stop
            .then(crate::tesla_traffic_stop::TeslaTrafficStop::default);
        Ok(Self {
            tesla_stop,
            stop_line_decision: None,
            noo_stop: Default::default(),
            noo: None,
            tesla_blended: false,
            kova: None,
            vehicle,
            mpc: LongitudinalMpc::load(directory, crate::types::PlannerMode::Acc, dt)?,
            fcw: false,
            dt,
            desired_acceleration: acceleration,
            desired_speed: FirstOrderFilter::new(speed, 2., dt, true),
            target_acceleration: 0.,
            base_acceleration: 0.,
            target_speed: 0.,
            target_jerk: 0.,
            should_stop: false,
            lead_preview: 0.,
            preview_action_time: 0.,
            preview_acceleration: 0.,
            track_ids: [-1; 2],
            track_frames: [0; 2],
            speed_trajectory: [0.; 17],
            accel_trajectory: [0.; 17],
            jerk_trajectory: [0.; 17],
            cluster_ratio: 1.,
            reset_decel_timer: 0,
            reset_decel_start: 0.,
            cruise_kph: 0.,
            coasting: CruiseCoastingPlan::default(),
            coasting_percent: 0,
            coasting_param_time: 1.,
            coasting_target: 0.,
            // No standstill seen yet: StopGo departure assist needs a real stop first.
            since_standstill: f64::INFINITY,
            signal_constraints: crate::signal::longitudinal::Constraints::default(),
            model_course: crate::signal::course::Session::for_vehicle(vehicle.model_course),
            model_course_active: false,
            queue_follow: crate::queue_follow::QueueFollow::default(),
            rolling_relief: 0.,
            lead_margin: crate::lead_margin::LeadMargin::default(),
            kova_sync_frame: 0,
        })
    }

    /// Owner hook after MPC target selection and coasting. The runtime supplies
    /// current validated observer decisions and monotonic time on every update.
    pub fn apply_signal_constraints(
        &mut self,
        input: &crate::signal::longitudinal::Input,
        course: impl FnOnce(f64, crate::signal::longitudinal::CourseStep) -> f64,
    ) {
        let mut output = crate::signal::longitudinal::Output {
            should_stop: self.should_stop,
            speed: self.target_speed,
            accel: self.target_acceleration,
            jerk: self.target_jerk,
            a_desired: self.desired_acceleration,
            coasting: self.coasting_target,
        };
        self.model_course_active = self
            .signal_constraints
            .apply_with(input, &mut output, course);
        self.should_stop = output.should_stop;
        self.target_speed = output.speed;
        self.target_acceleration = output.accel;
        self.target_jerk = output.jerk;
        self.desired_acceleration = output.a_desired;
        self.coasting_target = output.coasting;
    }

    /// `signalModelCourse` log events since the last call.
    pub fn take_course_events(&mut self) -> Vec<serde_json::Value> {
        self.model_course
            .as_mut()
            .map(crate::signal::course::Session::take_events)
            .unwrap_or_default()
    }

    pub fn signal_constraint_snapshot(&self) -> serde_json::Value {
        self.signal_constraints.snapshot()
    }

    pub fn parse_model(model: &Model) -> Result<Reference, Error> {
        let mut result = Reference {
            x: [0.; 13],
            speed: [0.; 13],
            acceleration: [0.; 13],
            jerk: [0.; 13],
        };
        if model.position.x.len() == 33
            && model.velocity.x.len() == 33
            && model.acceleration.x.len() == 33
        {
            for (i, time) in crate::longitudinal_mpc::TIMES.iter().enumerate() {
                result.x[i] = interp(*time, &TIMES, &model.position.x)?;
                result.speed[i] = interp(*time, &TIMES, &model.velocity.x)?;
                result.acceleration[i] = interp(*time, &TIMES, &model.acceleration.x)?;
            }
        }
        Ok(result)
    }

    fn update_tracks(&mut self, radar: &Radar) {
        for (index, lead) in [&radar.lead_one, &radar.lead_two].into_iter().enumerate() {
            let id = if lead.status && lead.radar && lead.radar_track_id >= 0 {
                lead.radar_track_id
            } else {
                -1
            };
            if id >= 0 && id == self.track_ids[index] {
                self.track_frames[index] += 1;
            } else if id >= 0 {
                self.track_ids[index] = id;
                self.track_frames[index] = 1;
            } else {
                self.track_ids[index] = -1;
                self.track_frames[index] = 0;
            }
        }
    }

    /// Planner tick period (s), 0.05 s in the runtime.
    pub fn dt(&self) -> f64 {
        self.dt
    }

    fn set_speed_filter(&mut self, value: f64) {
        self.desired_speed = FirstOrderFilter::new(value, 2., self.dt, true);
    }
}
