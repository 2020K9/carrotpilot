#[derive(Default)]
pub struct CarState {
    pub speed: f64,
    pub accel: f64,
    pub steer_angle: f64,
    pub steer_rate: f64,
    pub steer_torque: f64,
    /// `steeringTorqueEps` (MDPS12 output torque, non-standard unit): logged
    /// only, never used as a physical torque.
    pub steer_torque_eps: f64,
    /// `yawRate` (ESP12.YAW_RATE): the independent lateral acceleration the
    /// PIF shadow learner uses (`v * yawRate`).
    pub yaw_rate: f64,
    pub steering_pressed: bool,
    /// Either indicator lamp.
    pub blinker: bool,
    pub can_valid: bool,
    pub can_timeout: bool,
    pub drive: bool,
    pub parking_brake: bool,
    pub brake_hold: bool,
    pub driving_gear: bool,
    pub lat_enabled: bool,
    pub fault_temporary: bool,
    pub fault_permanent: bool,
    pub sensors_invalid: bool,
    pub invalid_lkas: bool,
    pub low_speed_alert: bool,
    pub standstill: bool,
    pub brake: bool,
    pub gas: bool,
    pub soft_hold: bool,
    pub carrot_cruise: bool,
    pub parallax_auto: u8,
    pub cancel: bool,
    pub cruise_enabled: bool,
    pub cruise_available: bool,
    pub cruise_cancel: bool,
    pub activate_cruise: i32,
    pub cruise_standstill: bool,
    pub left_blinker: bool,
    pub right_blinker: bool,
    pub stock_aeb: bool,
    pub stock_fcw: bool,
    pub acc_faulted: bool,
    pub door_open: bool,
    pub seatbelt_unlatched: bool,
    pub button_events: bool,
    pub cruise: f64,
    pub cluster: f64,
    pub cluster_ratio: f64,
    pub steer_curvature: f64,
}
pub use openpilot_control_policy::lateral_readiness::LiveParameters;
#[derive(Default)]
pub struct TorqueParameters {
    pub use_params: bool,
    pub factor: f32,
    pub offset: f32,
    pub friction: f32,
}
#[derive(Default)]
pub struct Selfdrive {
    pub current: bool,
    pub enabled: bool,
    pub active: bool,
    pub soft_disabling: bool,
    pub personality: u16,
    pub visual_alert: u16,
    /// `alertType` ("eventName/eventType"), for the CCNC cluster texts.
    pub alert_type: String,
}
#[derive(Default)]
pub struct Model {
    pub desired_curvature: f64,
    pub jetlink_latched: bool,
    pub jetlink: bool,
    pub lane_change: bool,
    /// laneChangeStarting (JetlinkLaneChangeBoost).
    pub lane_change_starting: bool,
    /// laneChangeFinishing (Parallax steering yield).
    pub lane_change_finishing: bool,
    /// modelV2.meta.desire ordinal: 0 none, 1 turnLeft, 2 turnRight.
    pub meta_desire: u16,
    pub lane_left: bool,
    pub lane_right: bool,
    /// meta.assistantLaneSignalId / Route (carrot voice_indicator).
    pub assistant_id: String,
    pub assistant_route: String,
    pub desire: Vec<f64>,
    pub orientation_x: Vec<f64>,
    pub orientation_y: Vec<f64>,
    pub acceleration_y: Vec<f64>,
    /// Ego lane lines (laneLines[1] left, [2] right) and the plan, for
    /// laneless centring.
    pub lane_x: Vec<f64>,
    pub left_y: Vec<f64>,
    pub right_y: Vec<f64>,
    pub left_prob: f64,
    pub right_prob: f64,
    /// laneLines[3], for PocketLaneHold.
    pub outer_y: Vec<f64>,
    pub outer_prob: f64,
    pub path_x: Vec<f64>,
    pub path_y: Vec<f64>,
    /// `action.parallax*`, None in mode 0.
    pub parallax: Option<Parallax>,
}
/// carrot-wip `carrot_cruise.py`: Parallax's request for one model frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parallax {
    /// CarrotCruiseMode it was made for: 1 speed, 2 speed and steering, 3 automatic.
    pub mode: u8,
    pub section: u8,
    pub acceleration: f64,
    pub curvature: f64,
    pub stop: bool,
    /// The camera frame it belongs to, monotonic ns.
    pub frame_time: u64,
}
#[derive(Default)]
pub struct LongPlan {
    pub acceleration: f64,
    pub speed: f64,
    pub jerk: f64,
    pub stop: bool,
    pub speeds: Vec<f64>,
    pub has_lead: bool,
    pub x_state: i32,
    pub coast_target: f64,
    pub coast_percent: u8,
    pub cruise_source: bool,
    pub fcw: bool,
    pub cruise_target: f64,
    /// `trafficState` (0 off, 1 red, 2 green) and `desiredDistance` (m).
    pub traffic_state: i32,
    pub signal_blocked: bool,
    pub desired_distance: f64,
    pub lead_source: bool,
    pub signal_assist_action: i32,
    pub signal_observation_color: u8,
}
#[derive(Default)]
pub struct LateralPlan {
    pub lane_lines: bool,
    pub solution_valid: bool,
    pub psis: Vec<f64>,
    pub curvatures: Vec<f64>,
    pub distances: Vec<f64>,
}
#[derive(Default)]
pub struct Lead {
    pub status: bool,
    pub distance: f64,
    pub relative_speed: f64,
    pub radar: bool,
    pub path: f64,
    pub radar_track_id: i32,
    pub model_prob: f64,
    pub y_rel: f64,
    pub a_lead_k: f64,
    pub v_lead: f64,
}
#[derive(Default)]
pub struct Radar {
    pub lead: Lead,
    pub lead_two: bool,
    pub cut_in: bool,
    pub leads_cut_in: bool,
    pub can_error: bool,
    pub radar_fault: bool,
    pub wrong_config: bool,
    pub radar_unavailable_temporary: bool,
}
#[derive(Default)]
pub struct Carrot {
    pub desired: f64,
    pub turn_speed: f64,
    pub active: i32,
    pub turn_distance: f64,
    pub speed_type: i32,
    pub speed_limit: f64,
    pub turn_type: String,
    pub road_limit: f64,
    pub turn_info: i32,
    pub sdi: String,
    pub desired_source: String,
}
#[derive(Default)]
pub struct Pose {
    pub orientation: [f64; 3],
    pub angular: [f64; 3],
}
#[derive(Default)]
pub struct Inputs {
    pub startup: openpilot_control_policy::lateral_readiness::State,
    pub car: CarState,
    pub live: LiveParameters,
    pub torque: TorqueParameters,
    pub selfdrive: Selfdrive,
    pub model: Model,
    pub longitudinal: LongPlan,
    pub lateral: LateralPlan,
    pub radar: Radar,
    pub carrot: Carrot,
    pub output_torque: f64,
    /// `carOutput.actuatorsOutput.torqueOutputCan`: the value actually sent over
    /// CAN (after the card's limit), for the shadow learner's authority check.
    pub output_can: f64,
    pub output_angle: f64,
    pub output_curvature: f64,
    pub delay: f64,
    pub override_long: bool,
    pub vehicle_fault: bool,
    pub distracted: bool,
    pub monitoring_disabled: bool,
    pub assistance_valid: bool,
    pub left_depart: bool,
    pub right_depart: bool,
    pub torque_checks: bool,
    pub model_checks: bool,
    pub carrot_fresh: bool,
    pub stop_object_inputs: bool,
    pub driver_monitoring_alert: u8,
    pub center_to_front_ratio: f64,
    pub plan_age: f64,
    /// modelV2, longitudinalPlan and carState are valid and under 150 ms old.
    pub parallax_inputs: bool,
    /// carrot `entry_fresh` per topic: alive, valid and under 120 ms old.
    pub car_control_fresh: bool,
    pub car_state_fresh: bool,
    pub radar_fresh: bool,
    pub plan_fresh: bool,
    /// radarState `logMonoTime`, the lead entry observer's clock.
    pub radar_stamp_ns: u64,
    /// Monotonic seconds of this control frame.
    pub now: f64,
    pub frame: i64,
    pub long_time: u64,
    pub model_time: u64,
    pub calibration: Option<[f64; 3]>,
    pub pose: Option<Pose>,
}

impl Inputs {
    pub fn entry_car(&self) -> openpilot_control_policy::lead_entry::CarState {
        let cs = &self.car;
        openpilot_control_policy::lead_entry::CarState {
            v_ego: cs.speed,
            a_ego: cs.accel,
            can_valid: cs.can_valid,
            drive: cs.drive,
            cruise_available: cs.cruise_available,
            cruise_standstill: cs.cruise_standstill,
            gas_pressed: cs.gas,
            brake_pressed: cs.brake,
            standstill: cs.standstill,
            brake_hold_active: cs.brake_hold,
            parking_brake: cs.parking_brake,
            soft_hold_active: cs.soft_hold,
            stock_aeb: cs.stock_aeb,
            stock_fcw: cs.stock_fcw,
            acc_faulted: cs.acc_faulted,
            door_open: cs.door_open,
            seatbelt_unlatched: cs.seatbelt_unlatched,
            carrot_cruise: cs.carrot_cruise,
            left_blinker: cs.left_blinker,
            right_blinker: cs.right_blinker,
            steering_pressed: cs.steering_pressed,
            button_events: cs.button_events,
            steering_angle_deg: cs.steer_angle,
            activate_cruise: cs.activate_cruise,
        }
    }

    pub fn entry_radar(&self) -> openpilot_control_policy::lead_entry::Radar {
        let radar = &self.radar;
        openpilot_control_policy::lead_entry::Radar {
            lead: openpilot_control_policy::lead_entry::RadarLead {
                status: radar.lead.status,
                radar: radar.lead.radar,
                radar_track_id: radar.lead.radar_track_id,
                model_prob: radar.lead.model_prob,
                y_rel: radar.lead.y_rel,
                a_lead_k: radar.lead.a_lead_k,
                v_lead: radar.lead.v_lead,
                v_rel: radar.lead.relative_speed,
                d_rel: radar.lead.distance,
            },
            lead_two_status: radar.lead_two,
            cut_in_risk_status: radar.cut_in,
            leads_cut_in: radar.leads_cut_in,
            errors: openpilot_control_policy::lead_entry::RadarErrors {
                can_error: radar.can_error,
                radar_fault: radar.radar_fault,
                wrong_config: radar.wrong_config,
                radar_unavailable_temporary: radar.radar_unavailable_temporary,
            },
        }
    }

    pub fn entry_plan(&self) -> openpilot_control_policy::lead_entry::Plan {
        use openpilot_control_policy::lead_entry::PlanSource;
        let plan = &self.longitudinal;
        openpilot_control_policy::lead_entry::Plan {
            desired_distance: plan.desired_distance,
            source: if plan.lead_source {
                PlanSource::Lead0
            } else if plan.cruise_source {
                PlanSource::Cruise
            } else {
                PlanSource::Other
            },
            x_state: plan.x_state,
            signal_assist_action: plan.signal_assist_action,
            signal_observation_color: plan.signal_observation_color,
            should_stop: plan.stop,
            fcw: plan.fcw,
        }
    }

    pub fn startup_inputs(&self) -> openpilot_control_policy::lateral_readiness::Inputs<'_> {
        use openpilot_control_policy::lateral_readiness::{Car, Inputs as StartupInputs, Lane};
        StartupInputs {
            state: &self.startup,
            live: &self.live,
            car: Car {
                can_valid: self.car.can_valid,
                fault_temporary: self.car.fault_temporary,
                fault_permanent: self.car.fault_permanent,
                values: [
                    self.car.speed,
                    self.car.steer_angle,
                    self.car.steer_rate,
                    self.car.steer_torque,
                ],
            },
            desired_curvature: self.model.desired_curvature,
            lane: Lane {
                use_lane_lines: self.lateral.lane_lines,
                solution_valid: self.lateral.solution_valid,
                psis: &self.lateral.psis,
                curvatures: &self.lateral.curvatures,
                distances: &self.lateral.distances,
            },
        }
    }
}
