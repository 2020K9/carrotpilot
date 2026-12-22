use crate::{config::text, inputs::*, Error};
use openpilot_cereal::{
    car_capnp::car_state::GearShifter,
    log_capnp::{self, event},
};
use openpilot_messaging::state::{State, Topic};

macro_rules! service {
    ($state:expr, $name:literal, $variant:ident) => {
        match $state.topic($name)?.event()?.which()? {
            event::$variant(value) => value?,
            _ => return Err(Error::Contract("unexpected subscribed service")),
        }
    };
}
fn floats(values: capnp::primitive_list::Reader<'_, f32>) -> Vec<f64> {
    values.iter().map(f64::from).collect()
}
fn ordinal<T: Into<u16>>(value: Result<T, capnp::NotInSchema>) -> u16 {
    match value {
        Ok(v) => v.into(),
        Err(capnp::NotInSchema(v)) => v,
    }
}

pub fn decode_model(state: &State, centering: bool) -> Result<Model, Error> {
    let model = service!(state, "modelV2", ModelV2);
    let meta = model.get_meta()?;
    let jetlink = model.get_jetlink()?;
    let mut value = Model {
        desired_curvature: f64::from(model.get_action()?.get_desired_curvature()),
        jetlink_latched: jetlink.get_loss_latched(),
        jetlink: jetlink.get_source() == Ok(log_capnp::jetlink_frame_status::Source::Jetlink),
        lane_change: meta.get_lane_change_state() != Ok(log_capnp::LaneChangeState::Off),
        lane_change_starting: meta.get_lane_change_state()
            == Ok(log_capnp::LaneChangeState::LaneChangeStarting),
        lane_change_finishing: meta.get_lane_change_state()
            == Ok(log_capnp::LaneChangeState::LaneChangeFinishing),
        meta_desire: ordinal(meta.get_desire()),
        lane_left: meta.get_lane_change_direction() == Ok(log_capnp::LaneChangeDirection::Left),
        lane_right: meta.get_lane_change_direction() == Ok(log_capnp::LaneChangeDirection::Right),
        assistant_id: meta
            .get_assistant_lane_signal_id()
            .ok()
            .and_then(|t| t.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
        assistant_route: meta
            .get_assistant_lane_signal_route()
            .ok()
            .and_then(|t| t.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
        desire: floats(meta.get_desire_state()?),
        orientation_x: floats(model.get_orientation()?.get_x()?),
        orientation_y: floats(model.get_orientation()?.get_y()?),
        acceleration_y: floats(model.get_acceleration()?.get_y()?),
        parallax: decode_parallax(model)?,
        ..Model::default()
    };
    if centering {
        let lines = model.get_lane_lines()?;
        if lines.len() > 1 {
            let left = lines.get(1);
            value.lane_x = floats(left.get_x()?);
            value.left_y = floats(left.get_y()?);
        }
        if lines.len() > 2 {
            value.right_y = floats(lines.get(2).get_y()?);
        }
        let probs = model.get_lane_line_probs()?;
        if probs.len() > 1 {
            value.left_prob = f64::from(probs.get(1));
        }
        if probs.len() > 2 {
            value.right_prob = f64::from(probs.get(2));
        }
        if lines.len() > 3 && probs.len() > 3 {
            value.outer_y = floats(lines.get(3).get_y()?);
            value.outer_prob = f64::from(probs.get(3));
        }
        let position = model.get_position()?;
        value.path_x = floats(position.get_x()?);
        value.path_y = floats(position.get_y()?);
    }
    Ok(value)
}

fn decode_parallax(model: log_capnp::model_data_v2::Reader) -> Result<Option<Parallax>, Error> {
    let action = model.get_action()?;
    let mode = action.get_parallax_mode();
    Ok((1..=3).contains(&mode).then(|| Parallax {
        section: action.get_parallax_section(),
        mode,
        acceleration: f64::from(action.get_parallax_acceleration()),
        curvature: f64::from(action.get_parallax_curvature()),
        stop: action.get_parallax_should_stop(),
        frame_time: model.get_timestamp_eof(),
    }))
}

/// carrot `entry_fresh`: alive, valid, received and stamped within 120 ms.
fn entry_fresh(state: &State, name: &str, now: f64) -> bool {
    state.topic(name).is_ok_and(|topic| {
        topic.alive
            && topic.valid
            && (0. ..=0.12).contains(&(now - topic.receive_time))
            && (0. ..=0.12).contains(&(now - topic.log_mono_time as f64 * 1e-9))
    })
}

/// `carrot_cruise.candidate`: published less than 150 ms ago and alive.
fn recent(topic: &Topic, now: f64) -> bool {
    topic.valid
        && topic.alive
        && topic.log_mono_time != 0
        && (0. ..0.15).contains(&(now - topic.log_mono_time as f64 * 1e-9))
}

pub fn decode(state: &State, now: f64) -> Result<Inputs, Error> {
    decode_with_model(state, now, decode_model(state, true)?)
}

pub fn decode_with_model(state: &State, now: f64, model: Model) -> Result<Inputs, Error> {
    let car = service!(state, "carState", CarState);
    let cruise = car.get_cruise_state()?;
    let car = CarState {
        speed: f64::from(car.get_v_ego()),
        accel: f64::from(car.get_a_ego()),
        steer_angle: f64::from(car.get_steering_angle_deg()),
        steer_rate: f64::from(car.get_steering_rate_deg()),
        steer_torque: f64::from(car.get_steering_torque()),
        steer_torque_eps: f64::from(car.get_steering_torque_eps()),
        yaw_rate: f64::from(car.get_yaw_rate()),
        steering_pressed: car.get_steering_pressed(),
        blinker: car.get_left_blinker() || car.get_right_blinker(),
        can_valid: car.get_can_valid(),
        can_timeout: car.get_can_timeout(),
        drive: matches!(car.get_gear_shifter(), Ok(GearShifter::Drive)),
        parking_brake: car.get_parking_brake(),
        brake_hold: car.get_brake_hold_active(),
        driving_gear: !matches!(
            car.get_gear_shifter(),
            Ok(GearShifter::Neutral
                | GearShifter::Park
                | GearShifter::Reverse
                | GearShifter::Unknown)
        ),
        lat_enabled: car.get_lat_enabled(),
        fault_temporary: car.get_steer_fault_temporary(),
        fault_permanent: car.get_steer_fault_permanent(),
        sensors_invalid: car.get_vehicle_sensors_invalid(),
        invalid_lkas: car.get_invalid_lkas_setting(),
        low_speed_alert: car.get_low_speed_alert(),
        standstill: car.get_standstill(),
        brake: car.get_brake_pressed(),
        gas: car.get_gas_pressed(),
        soft_hold: car.get_soft_hold_active() > 0,
        carrot_cruise: car.get_carrot_cruise() > 0,
        parallax_auto: car.get_parallax_auto_state(),
        cancel: car.get_cruise_cancel_state() || car.get_activate_cruise() < 0,
        cruise_enabled: cruise.get_enabled(),
        cruise_available: cruise.get_available(),
        cruise_cancel: car.get_cruise_cancel_state(),
        activate_cruise: i32::from(car.get_activate_cruise()),
        cruise_standstill: cruise.get_standstill(),
        left_blinker: car.get_left_blinker(),
        right_blinker: car.get_right_blinker(),
        stock_aeb: car.get_stock_aeb(),
        stock_fcw: car.get_stock_fcw(),
        acc_faulted: car.get_acc_faulted(),
        door_open: car.get_door_open(),
        seatbelt_unlatched: car.get_seatbelt_unlatched(),
        button_events: car.get_button_events()?.len() > 0,
        cruise: f64::from(car.get_v_cruise()),
        cluster: f64::from(car.get_v_cruise_cluster()),
        cluster_ratio: f64::from(car.get_v_clu_ratio()),
        steer_curvature: f64::from(car.get_steering_curvature()),
    };
    let live = service!(state, "liveParameters", LiveParameters);
    let center_to_front_ratio = f64::from(live.get_center_to_front_ratio());
    let live = LiveParameters {
        stiffness: f64::from(live.get_stiffness_factor()),
        ratio: f64::from(live.get_steer_ratio()),
        offset: f64::from(live.get_angle_offset_deg()),
        roll: f64::from(live.get_roll()),
        valid: live.get_valid(),
        sensor_valid: live.get_sensor_valid(),
        posenet_valid: live.get_posenet_valid(),
    };
    let torque = service!(state, "liveTorqueParameters", LiveTorqueParameters);
    let torque = TorqueParameters {
        use_params: torque.get_use_params(),
        factor: torque.get_lat_accel_factor_filtered(),
        offset: torque.get_lat_accel_offset_filtered(),
        friction: torque.get_friction_coefficient_filtered(),
    };
    let driving = service!(state, "selfdriveState", SelfdriveState);
    let topic = state.topic("selfdriveState")?;
    // Use the service's ordinary ten-period liveness window, including during replay.
    let current = topic.seen
        && topic.valid
        && (0. ..10. / topic.service.frequency).contains(&(now - topic.receive_time));
    let selfdrive = Selfdrive {
        current,
        enabled: current && driving.get_enabled(),
        active: current && driving.get_active(),
        soft_disabling: driving.get_state()
            == Ok(log_capnp::selfdrive_state::OpenpilotState::SoftDisabling),
        personality: ordinal(driving.get_personality()),
        visual_alert: ordinal(driving.get_alert_hud_visual()),
        alert_type: driving
            .get_alert_type()
            .ok()
            .and_then(|text| text.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
    };
    let plan = service!(state, "longitudinalPlan", LongitudinalPlan);
    let longitudinal = LongPlan {
        acceleration: f64::from(plan.get_a_target()),
        speed: f64::from(plan.get_v_target_now()),
        jerk: f64::from(plan.get_j_target_now()),
        stop: plan.get_should_stop(),
        speeds: floats(plan.get_speeds()?),
        has_lead: plan.get_has_lead(),
        x_state: plan.get_x_state(),
        coast_target: f64::from(plan.get_cruise_coasting_target()),
        coast_percent: plan.get_cruise_coasting_percent(),
        cruise_source: plan.get_longitudinal_plan_source()
            == Ok(log_capnp::longitudinal_plan::LongitudinalPlanSource::Cruise),
        fcw: plan.get_fcw(),
        cruise_target: f64::from(plan.get_cruise_target()),
        traffic_state: plan.get_traffic_state(),
        signal_blocked: plan.get_signal_assist_action() == 1
            || matches!(plan.get_signal_observation_color(), 1 | 3),
        desired_distance: f64::from(plan.get_desired_distance()),
        lead_source: plan.get_longitudinal_plan_source()
            == Ok(log_capnp::longitudinal_plan::LongitudinalPlanSource::Lead0),
        signal_assist_action: i32::from(plan.get_signal_assist_action()),
        signal_observation_color: plan.get_signal_observation_color(),
    };
    let lateral = service!(state, "lateralPlan", LateralPlan);
    let lateral = LateralPlan {
        lane_lines: lateral.get_use_lane_lines(),
        solution_valid: lateral.get_mpc_solution_valid(),
        psis: floats(lateral.get_psis()?),
        curvatures: floats(lateral.get_curvatures()?),
        distances: floats(lateral.get_distances()?),
    };
    let radar = service!(state, "radarState", RadarState);
    let lead = radar.get_lead_one()?;
    let radar = Radar {
        lead: Lead {
            status: lead.get_status(),
            distance: f64::from(lead.get_d_rel()),
            relative_speed: f64::from(lead.get_v_rel()),
            radar: lead.get_radar(),
            path: f64::from(lead.get_d_path()),
            radar_track_id: lead.get_radar_track_id(),
            model_prob: f64::from(lead.get_model_prob()),
            y_rel: f64::from(lead.get_y_rel()),
            a_lead_k: f64::from(lead.get_a_lead_k()),
            v_lead: f64::from(lead.get_v_lead()),
        },
        lead_two: radar.get_lead_two()?.get_status(),
        cut_in: radar.get_lead_cut_in_risk()?.get_status(),
        leads_cut_in: radar.get_leads_cut_in()?.len() > 0,
        can_error: radar.get_radar_errors()?.get_can_error(),
        radar_fault: radar.get_radar_errors()?.get_radar_fault(),
        wrong_config: radar.get_radar_errors()?.get_wrong_config(),
        radar_unavailable_temporary: radar
            .get_radar_errors()?
            .get_radar_unavailable_temporary(),
    };
    let output = service!(state, "carOutput", CarOutput).get_actuators_output()?;
    let carrot = if state.topic("carrotMan")?.fresh(now, 1.) {
        let carrot = service!(state, "carrotMan", CarrotMan);
        Carrot {
            desired: f64::from(carrot.get_desired_speed()),
            turn_speed: f64::from(carrot.get_v_turn_speed()),
            active: carrot.get_active_carrot(),
            turn_distance: f64::from(carrot.get_x_dist_to_turn()),
            speed_type: carrot.get_x_spd_type(),
            speed_limit: f64::from(carrot.get_x_spd_limit()),
            turn_type: text(carrot.get_atc_type()?)?,
            road_limit: f64::from(carrot.get_n_road_limit_speed()),
            turn_info: carrot.get_x_turn_info(),
            sdi: text(carrot.get_sz_sdi_descr()?)?,
            desired_source: text(carrot.get_desired_source()?)?,
        }
    } else {
        Carrot::default()
    };
    let carrot_fresh = carrot.desired > 0. && carrot.desired <= 250.;
    let mut input = Inputs {
        startup: crate::readiness::decode(state)?,
        car,
        live,
        torque,
        selfdrive,
        model,
        longitudinal,
        lateral,
        radar,
        carrot,
        output_torque: f64::from(output.get_torque()),
        output_can: f64::from(output.get_torque_output_can()),
        output_angle: f64::from(output.get_steering_angle_deg()),
        output_curvature: f64::from(output.get_curvature()),
        delay: f64::from(service!(state, "liveDelay", LiveDelay).get_lateral_delay()),
        override_long: service!(state, "onroadEvents", OnroadEvents)
            .iter()
            .any(|event| event.get_override_longitudinal()),
        vehicle_fault: service!(state, "onroadEvents", OnroadEvents)
            .iter()
            .any(|event| {
                matches!(
                    event.get_name(),
                    Ok(log_capnp::onroad_event::EventName::PandaCanFault)
                )
            }),
        monitoring_disabled: service!(state, "driverMonitoringState", DriverMonitoringState)
            .get_dm2_disabled(),
        distracted: service!(state, "driverMonitoringState", DriverMonitoringState)
            .get_alert_level()
            == Ok(log_capnp::driver_monitoring_state::AlertLevel::Three),
        assistance_valid: state.topic("driverAssistance")?.valid,
        torque_checks: state.all_checks(&["liveTorqueParameters"])?,
        model_checks: state.all_checks(&["modelV2"])?,
        carrot_fresh,
        // Only export a current, enabled DM warning (including AlwaysOnDM).
        driver_monitoring_alert: {
            let dm = service!(state, "driverMonitoringState", DriverMonitoringState);
            if !state.all_checks(&["driverMonitoringState"])? || dm.get_dm2_disabled() {
                0
            } else {
                match dm.get_alert_level() {
                    Ok(log_capnp::driver_monitoring_state::AlertLevel::One) => 1,
                    Ok(log_capnp::driver_monitoring_state::AlertLevel::Two) => 2,
                    Ok(log_capnp::driver_monitoring_state::AlertLevel::Three) => 3,
                    _ => 0,
                }
            }
        },
        center_to_front_ratio,
        stop_object_inputs: state.all_checks(&["longitudinalPlan", "radarState"])?
            && (0. ..=0.2).contains(
                &((state.frame() - state.topic("longitudinalPlan")?.receive_frame) as f64 * 0.01),
            )
            && (0. ..=0.2).contains(
                &((state.frame() - state.topic("radarState")?.receive_frame) as f64 * 0.01),
            ),
        frame: state.frame(),
        parallax_inputs: recent(state.topic("modelV2")?, now)
            && recent(state.topic("longitudinalPlan")?, now)
            && recent(state.topic("carState")?, now),
        now,
        plan_age: (state.frame() - state.topic("longitudinalPlan")?.receive_frame) as f64 * 0.01,
        long_time: state.topic("longitudinalPlan")?.log_mono_time,
        model_time: state.topic("modelV2")?.log_mono_time,
        car_control_fresh: entry_fresh(state, "carControl", now),
        car_state_fresh: entry_fresh(state, "carState", now),
        radar_fresh: entry_fresh(state, "radarState", now),
        plan_fresh: entry_fresh(state, "longitudinalPlan", now),
        radar_stamp_ns: state.topic("radarState")?.log_mono_time,
        ..Inputs::default()
    };
    if input.assistance_valid {
        let assistance = service!(state, "driverAssistance", DriverAssistance);
        input.left_depart = assistance.get_left_lane_departure();
        input.right_depart = assistance.get_right_lane_departure();
    }
    if state.topic("liveCalibration")?.updated {
        let values = service!(state, "liveCalibration", LiveCalibration).get_rpy_calib()?;
        if values.len() != 3 {
            return Err(Error::Contract("calibration dimensions"));
        }
        input.calibration = Some([values.get(0), values.get(1), values.get(2)].map(f64::from));
    }
    if state.topic("livePose")?.updated {
        let pose = service!(state, "livePose", LivePose);
        let orientation = pose.get_orientation_n_e_d()?;
        let angular = pose.get_angular_velocity_device()?;
        input.pose = Some(Pose {
            orientation: [
                orientation.get_x(),
                orientation.get_y(),
                orientation.get_z(),
            ]
            .map(f64::from),
            angular: [angular.get_x(), angular.get_y(), angular.get_z()].map(f64::from),
        });
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_expires_for_steering_and_display_even_while_the_topic_is_alive() {
        let mut state = State::new(&crate::SERVICES, Default::default()).unwrap();
        let mut message = capnp::message::Builder::new_default();
        let mut event = message.init_root::<event::Builder>();
        event.set_valid(true);
        let mut carrot = event.init_carrot_man();
        carrot.set_desired_speed(75);
        carrot.set_v_turn_speed(-50);
        carrot.set_atc_type("turn left");
        carrot.set_active_carrot(3);
        let bytes = capnp::serialize::write_message_to_words(&message);
        state.update(10., std::slice::from_ref(&bytes)).unwrap();

        let fresh = decode(&state, 11.).unwrap();
        assert!(fresh.carrot_fresh);
        assert_eq!(fresh.carrot.turn_speed, -50.);
        assert_eq!(fresh.carrot.turn_type, "turn left");
        state.update(11.01, &[]).unwrap();
        assert!(state.topic("carrotMan").unwrap().alive);
        let expired = decode(&state, 11.01).unwrap();
        assert!(!expired.carrot_fresh);
        assert_eq!(expired.carrot.turn_speed, 0.);
        assert!(expired.carrot.turn_type.is_empty());
        assert_eq!(expired.carrot.active, 0);
        state.update(12., &[bytes]).unwrap();
        assert!(!decode(&state, 11.99).unwrap().carrot_fresh);
        assert!(decode(&state, 12.).unwrap().carrot_fresh);
    }

    #[test]
    fn engagement_expires_between_publications_and_returns_with_a_valid_state() {
        let mut state = State::new(&crate::SERVICES, Default::default()).unwrap();
        let mut message = capnp::message::Builder::new_default();
        let mut event = message.init_root::<event::Builder>();
        event.set_valid(true);
        let mut driving = event.init_selfdrive_state();
        driving.set_active(true);
        driving.set_enabled(true);
        let bytes = capnp::serialize::write_message_to_words(&message);
        state.update(1., std::slice::from_ref(&bytes)).unwrap();
        assert!(decode(&state, 1.02).unwrap().selfdrive.enabled);
        let expired = decode(&state, 1.11).unwrap().selfdrive;
        assert!(!expired.current && !expired.active && !expired.enabled);
        state.update(1.12, &[bytes]).unwrap();
        assert!(decode(&state, 1.13).unwrap().selfdrive.active);
        message
            .get_root::<event::Builder>()
            .unwrap()
            .set_valid(false);
        state
            .update(1.14, &[capnp::serialize::write_message_to_words(&message)])
            .unwrap();
        assert!(!decode(&state, 1.14).unwrap().selfdrive.enabled);
    }
}
