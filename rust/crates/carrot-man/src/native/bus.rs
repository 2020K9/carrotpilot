use crate::{
    curve::ModelPath,
    navigation::v2,
    serv::{CarState, GpsInput, InstructionInput},
    Error,
};
use openpilot_cereal::{
    car_capnp::car_state,
    log_capnp::{event, nav_instruction, LaneChangeDirection, LaneChangeState},
};
use openpilot_messaging::state::State;
use openpilot_navd::geometry::Coordinate;

#[path = "bus_v2.rs"]
mod navi;

pub struct Inputs {
    pub car: Option<CarState>,
    pub selfdrive_alive: bool,
    pub distance_traveled: f64,
    pub selfdrive_active: bool,
    pub model: ModelPath,
    pub model_usable: bool,
    pub model_stamp: u64,
    pub gps: GpsInput,
    pub v2: Option<v2::Payload>,
    pub v2_alive: bool,
    pub navd_route: Option<Vec<Coordinate>>,
    pub instruction: Option<InstructionInput>,
    pub x_state: i64,
    pub traffic_state: i64,
    pub network_connected: bool,
    /// preLaneChange side from modelV2.meta: 1 left, 2 right, 0 not waiting.
    pub lane_change_wait: u8,
    /// SpeedSync beacon (UDP 7705): carState.gearShifter as the raw
    /// lowercase name ("drive", "reverse", ...), empty when carState is dead.
    pub gear_raw: String,
    /// SpeedSync beacon: carState.steeringRateDeg (left positive).
    pub steering_rate_deg: f64,
    /// HeadingSync beacon: livePose yaw rate in deg/s (right positive
    /// candidate convention), None when livePose is dead or invalid.
    pub live_pose_yaw_rate_deg_s: Option<f64>,
}

macro_rules! topic {
    ($state:expr,$name:expr,$variant:ident) => {{
        let event::$variant(value) = $state.topic($name)?.event()?.which()? else {
            return Err(Error::Contract("cereal service union"));
        };
        value?
    }};
}

fn text(value: capnp::text::Reader<'_>) -> Result<String, Error> {
    value
        .to_str()
        .map(str::to_owned)
        .map_err(|_| Error::Contract("invalid cereal UTF-8"))
}
pub fn car(reader: car_state::Reader<'_>) -> Result<CarState, Error> {
    Ok(CarState {
        v_ego: f64::from(reader.get_v_ego()),
        a_ego: f64::from(reader.get_a_ego()),
        v_clu_ratio: f64::from(reader.get_v_clu_ratio()),
        v_ego_cluster: f64::from(reader.get_v_ego_cluster()),
        v_cruise: f64::from(reader.get_v_cruise()),
        cruise_speed: f64::from(reader.get_cruise_state()?.get_speed()),
        log_carrot: text(reader.get_log_carrot()?)?,
        speed_limit: f64::from(reader.get_speed_limit()),
        speed_limit_distance: f64::from(reader.get_speed_limit_distance()),
        speed_bump_distance: f64::from(reader.get_speed_bump_distance()),
        school_zone_active: reader.get_school_zone_active(),
        vehicle_navi_active: reader.get_vehicle_navi_active(),
        vehicle_navi_speed: f64::from(reader.get_vehicle_navi_speed()),
        vehicle_navi_section_active: reader.get_vehicle_navi_section_active(),
        vehicle_navi_available: reader.get_vehicle_navi_available(),
        vehicle_navi_curve_distance: f64::from(reader.get_vehicle_navi_curve_distance()),
        vehicle_navi_curve_speed: f64::from(reader.get_vehicle_navi_curve_speed()),
        vehicle_navi_curve_curvature: f64::from(reader.get_vehicle_navi_curve_curvature()),
        vehicle_navi_curve_route_active: reader.get_vehicle_navi_curve_route_active(),
        vehicle_navi_curve_route_state: reader.get_vehicle_navi_curve_route_state(),
        vehicle_navi_curve_target_speed: f64::from(reader.get_vehicle_navi_curve_target_speed()),
        vehicle_navi_curve_is_ramp: reader.get_vehicle_navi_curve_is_ramp(),
        vehicle_navi_curve_road_allowed: reader.get_vehicle_navi_curve_road_allowed(),
        vehicle_navi_junction_type: reader.get_vehicle_navi_junction_type(),
        vehicle_navi_junction_side: reader.get_vehicle_navi_junction_side(),
        vehicle_navi_junction_distance: f64::from(reader.get_vehicle_navi_junction_distance()),
        vehicle_navi_junction_lane: reader.get_vehicle_navi_junction_lane(),
        vehicle_navi_frw_info: reader.get_vehicle_navi_frw_info(),
        navi_motorway: reader.get_navi_motorway(),
        vehicle_navi_controlled_access_road: reader.get_vehicle_navi_controlled_access_road(),
        gas_pressed: reader.get_gas_pressed(),
        brake_pressed: reader.get_brake_pressed(),
        steering_pressed: reader.get_steering_pressed(),
        steering_torque: f64::from(reader.get_steering_torque()),
        steering_angle_deg: f64::from(reader.get_steering_angle_deg()),
        can_valid: reader.get_can_valid(),
        can_timeout: reader.get_can_timeout(),
        left_blindspot: reader.get_left_blindspot(),
        right_blindspot: reader.get_right_blindspot(),
    })
}

pub fn instruction(reader: nav_instruction::Reader<'_>) -> Result<InstructionInput, Error> {
    Ok(InstructionInput {
        distance_remaining: f64::from(reader.get_distance_remaining()),
        time_remaining: f64::from(reader.get_time_remaining()),
        speed_limit: f64::from(reader.get_speed_limit()),
        maneuver_distance: f64::from(reader.get_maneuver_distance()),
        primary_text: text(reader.get_maneuver_primary_text()?)?,
        kind: text(reader.get_maneuver_type()?)?,
        modifier: text(reader.get_maneuver_modifier()?)?,
    })
}
pub fn fallback(state: &State) -> Result<Option<nav_instruction::Reader<'_>>, Error> {
    let topic = state.topic("navInstruction")?;
    if !topic.alive || !topic.valid {
        return Ok(None);
    }
    Ok(Some(topic!(state, "navInstruction", NavInstruction)))
}

fn gear_raw_name(gear: car_state::GearShifter) -> &'static str {
    match gear {
        car_state::GearShifter::Park => "park",
        car_state::GearShifter::Reverse => "reverse",
        car_state::GearShifter::Neutral => "neutral",
        car_state::GearShifter::Drive => "drive",
        car_state::GearShifter::Sport => "sport",
        car_state::GearShifter::Low => "low",
        car_state::GearShifter::Brake => "brake",
        car_state::GearShifter::Eco => "eco",
        car_state::GearShifter::Manumatic => "manumatic",
        car_state::GearShifter::Unknown => "unknown",
    }
}

/// HeadingSync: livePose angularVelocityDevice.z as a right-positive
/// deg/s yaw rate. The sign is a candidate convention; the app verifies
/// it against the steering angle sign and flips if needed. (The Python
/// carrot_man.py read angularVelocityCalibrated, which LivePose does not
/// carry, so it always fell back to the steering model.)
fn live_pose_yaw_rate(state: &State) -> Option<f64> {
    let topic = state.topic("livePose").ok()?;
    if !topic.alive {
        return None;
    }
    let event::LivePose(pose) = topic.event().ok()?.which().ok()? else {
        return None;
    };
    let pose = pose.ok()?;
    let angular = pose.get_angular_velocity_device().ok()?;
    if !angular.get_valid() || !pose.get_inputs_o_k() || !pose.get_sensors_o_k() {
        return None;
    }
    let rate = f64::from(angular.get_z()).to_degrees();
    (rate.is_finite() && rate.abs() <= 60.0).then_some(rate)
}

pub fn read(state: &State, gps_service: &str) -> Result<Inputs, Error> {
    let car_topic = state.topic("carState")?;
    let (car, gear_raw, steering_rate_deg) = if car_topic.alive {
        let reader = topic!(state, "carState", CarState);
        let gear_raw = gear_raw_name(
            reader
                .get_gear_shifter()
                .unwrap_or(car_state::GearShifter::Unknown),
        )
        .to_owned();
        let steering_rate_deg = f64::from(reader.get_steering_rate_deg());
        let mut sample = car(reader)?;
        sample.can_valid &= car_topic.valid;
        (Some(sample), gear_raw, steering_rate_deg)
    } else {
        (None, String::new(), 0.0)
    };
    let selfdrive_topic = state.topic("selfdriveState")?;
    let selfdrive_alive = selfdrive_topic.alive && selfdrive_topic.valid;
    let selfdrive = topic!(state, "selfdriveState", SelfdriveState);
    let model = topic!(state, "modelV2", ModelV2);
    let model_topic = state.topic("modelV2")?;
    let model_usable = car_topic.alive && car_topic.valid && model_topic.alive && model_topic.valid;
    let meta = model.get_meta()?;
    let lane_change_wait = if model_usable
        && meta.get_lane_change_state().ok() == Some(LaneChangeState::PreLaneChange)
    {
        match meta.get_lane_change_direction().ok() {
            Some(LaneChangeDirection::Left) => 1,
            Some(LaneChangeDirection::Right) => 2,
            _ => 0,
        }
    } else {
        0
    };
    let xyz = model.get_position()?;
    let model_path = ModelPath {
        x: xyz.get_x()?.iter().map(f64::from).collect(),
        y: xyz.get_y()?.iter().map(f64::from).collect(),
        z: xyz.get_z()?.iter().map(f64::from).collect(),
        velocity: model
            .get_velocity()?
            .get_x()?
            .iter()
            .map(f64::from)
            .collect(),
        yaw_rate: model
            .get_orientation_rate()?
            .get_z()?
            .iter()
            .map(f64::from)
            .collect(),
    };
    let gps = if gps_service == "gpsLocationExternal" {
        topic!(state, gps_service, GpsLocationExternal)
    } else {
        topic!(state, gps_service, GpsLocation)
    };
    let gps_topic = state.topic(gps_service)?;
    let vehicle = topic!(state, "carState", CarState).get_vehicle_gps()?;
    let gps = GpsInput {
        gps_alive: gps_topic.alive,
        gps_valid: gps_topic.valid,
        gps_received: gps_topic.receive_time,
        gps_speed: f64::from(gps.get_speed()),
        car_valid: car_topic.alive && car_topic.valid,
        vehicle_valid: vehicle.get_valid(),
        vehicle_latitude: vehicle.get_latitude(),
        vehicle_longitude: vehicle.get_longitude(),
        vehicle_stamp: vehicle.get_sample_mono_time() as f64 / 1e9,
        vehicle_heading: vehicle
            .get_heading_valid()
            .then(|| f64::from(vehicle.get_heading_deg())),
        car_updated: car_topic.updated,
        control_updated: state.topic("carControl")?.updated,
        gps_updated: state.topic(gps_service)?.updated,
        has_fix: gps.get_has_fix(),
        bearing_deg: f64::from(gps.get_bearing_deg()),
        latitude: gps.get_latitude(),
        longitude: gps.get_longitude(),
    };
    let navi_topic = state.topic("carrotNavi")?;
    let v2_alive = navi_topic.alive && navi_topic.valid;
    let v2 = if v2_alive && navi_topic.updated {
        Some(navi::read(topic!(state, "carrotNavi", CarrotNavi))?)
    } else {
        None
    };
    let navd_route = if state.topic("navRouteNavd")?.updated {
        Some(
            topic!(state, "navRouteNavd", NavRouteNavd)
                .get_coordinates()?
                .iter()
                .map(|p| Coordinate::new(f64::from(p.get_latitude()), f64::from(p.get_longitude())))
                .collect(),
        )
    } else {
        None
    };
    let instruction = fallback(state)?.map(instruction).transpose()?;
    let plan_topic = state.topic("longitudinalPlan")?;
    let plan = topic!(state, "longitudinalPlan", LongitudinalPlan);
    let device = topic!(state, "deviceState", DeviceState);
    Ok(Inputs {
        car,
        selfdrive_alive,
        distance_traveled: f64::from(selfdrive.get_distance_traveled()),
        selfdrive_active: selfdrive_alive && selfdrive.get_active(),
        model: model_path,
        model_usable,
        model_stamp: model_topic.log_mono_time,
        gps,
        v2,
        v2_alive,
        navd_route,
        instruction,
        x_state: if plan_topic.alive {
            i64::from(plan.get_x_state())
        } else {
            0
        },
        traffic_state: if plan_topic.alive {
            i64::from(plan.get_traffic_state())
        } else {
            0
        },
        network_connected: device.get_network_type()?
            != openpilot_cereal::log_capnp::device_state::NetworkType::None,
        lane_change_wait,
        gear_raw,
        steering_rate_deg,
        live_pose_yaw_rate_deg_s: live_pose_yaw_rate(state),
    })
}
