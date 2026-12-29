use crate::{
    controller::{Command, Controls},
    inputs::Inputs,
    lateral::Log,
    longitudinal::State,
    parameters::Parameters,
    Error,
};
use capnp::{message::Builder, serialize};
use openpilot_cereal::{
    car_capnp::car_control::actuators::LongControlState,
    log_capnp::{controls_state, event},
};
use openpilot_control_policy::math::minimum;

/// `ControlsState.lateralOffReason`: the code the audit mirrors (applied.rs).
fn off(reason: crate::applied::Off) -> controls_state::LateralOff {
    use crate::applied::Off;
    use controls_state::LateralOff as Wire;
    match reason {
        Off::Active => Wire::Active,
        Off::NoSelfdrive => Wire::NoSelfdrive,
        Off::NotEngaged => Wire::NotEngaged,
        Off::AlwaysGear => Wire::AlwaysGear,
        Off::JetlinkLost => Wire::JetlinkLost,
        Off::LatDisabled => Wire::LatDisabled,
        Off::FaultTemporary => Wire::FaultTemporary,
        Off::FaultPermanent => Wire::FaultPermanent,
        Off::Standstill => Wire::Standstill,
        Off::LowSpeed => Wire::LowSpeed,
        Off::Suspended => Wire::Suspended,
        Off::Startup => Wire::Startup,
        Off::VehicleFault => Wire::VehicleFault,
        Off::ImpactReboot => Wire::ImpactReboot,
    }
}

pub fn state(state: State) -> LongControlState {
    match state {
        State::Off => LongControlState::Off,
        State::Pid => LongControlState::Pid,
        State::Stopping => LongControlState::Stopping,
        State::Starting => LongControlState::Starting,
    }
}
pub fn publish(
    controls: &mut Controls,
    input: &Inputs,
    command: &Command,
    params: &mut impl Parameters,
    mut clock: impl FnMut() -> u64,
) -> Result<[Vec<u8>; 2], Error> {
    let mut car = Builder::new_default();
    {
        let mut event = car.init_root::<event::Builder<'_>>();
        event.set_valid(input.car.can_valid && input.selfdrive.current);

        let mut cc = event.init_car_control();
        cc.set_enabled(command.enabled);
        cc.set_lat_active(command.lateral);
        cc.set_long_active(command.longitudinal);
        cc.set_left_blinker(command.left);
        cc.set_right_blinker(command.right);
        cc.set_assistant_lane_signal_id(command.assistant_id.as_str());
        {
            let mut actuators = cc.reborrow().init_actuators();
            actuators.set_long_control_state(state(controls.longitudinal.state));
            actuators.set_accel(command.accel);
            actuators.set_a_target(command.target);
            actuators.set_jerk(command.jerk);
            actuators.set_curvature(command.curvature);
            actuators.set_torque(command.torque);
            actuators.set_steering_angle_deg(command.angle);
            actuators.set_parallax_active(command.parallax);
        }
        cc.set_current_curvature(controls.curvature as f32);
        if let Some(pose) = &controls.pose {
            let mut orientation = cc.reborrow().init_orientation_n_e_d(3);
            for (i, value) in pose.orientation.iter().enumerate() {
                orientation.set(i as u32, *value as f32);
            }
            let mut angular = cc.reborrow().init_angular_velocity(3);
            for (i, value) in pose.angular.iter().enumerate() {
                angular.set(i as u32, *value as f32);
            }
        }
        let desired = if input.carrot_fresh {
            minimum(input.car.cluster, input.carrot.desired)
        } else {
            input.car.cluster
        };
        let mut speed = desired * (1. / 3.6);
        {
            let mut cruise = cc.reborrow().init_cruise_control();
            cruise.set_override(
                command.enabled && !command.longitudinal && controls.config.openpilot_long,
            );
            cruise.set_cancel(
                input.car.cruise_enabled && (!command.enabled || !controls.config.pcm_cruise),
            );
            if let Some(last) = input.longitudinal.speeds.last() {
                cruise.set_resume(command.enabled && input.car.cruise_standstill && *last > 0.1);
                speed = last
                    / if input.car.cluster_ratio > 0.5 {
                        input.car.cluster_ratio
                    } else {
                        1.
                    };
            }
        }
        crate::hud::write(
            controls,
            input,
            command,
            params,
            cc.init_hud_control(),
            desired,
            speed,
        )?;
    }
    controls.feedback(input, command);
    let mut message = Builder::new_default();
    {
        let mut event = message.init_root::<event::Builder<'_>>();
        event.set_valid(input.car.can_valid);
        event.set_log_mono_time(clock());
        let mut cs = event.init_controls_state();
        cs.set_curvature(controls.curvature as f32);
        cs.set_longitudinal_plan_mono_time(input.long_time);
        cs.set_lateral_plan_mono_time(input.model_time);
        cs.set_desired_curvature(controls.desired as f32);
        cs.set_desired_curvature_target(controls.target as f32);
        cs.set_long_control_state(state(controls.longitudinal.state));
        cs.set_up_accel_cmd(controls.longitudinal.pid.p as f32);
        cs.set_ui_accel_cmd(controls.longitudinal.pid.i as f32);
        cs.set_uf_accel_cmd(controls.longitudinal.pid.f as f32);
        write_monitoring_decel(input, cs.reborrow());
        cs.set_active_lane_line(controls.lane_lines);
        cs.set_parallax_steering_active(command.parallax_steering);
        lateral(
            controls,
            &command.log,
            cs.reborrow().init_lateral_control_state(),
        );
        // The tuning this frame ran with, and why lateral was off (or what was
        // overriding it). Appended fork fields: an older reader ignores them.
        let applied = command.applied;
        {
            let mut tuning = cs.reborrow().init_lateral_tuning();
            tuning.set_custom(applied.custom);
            tuning.set_custom_gains(applied.custom_gains);
            tuning.set_lat_accel_factor(applied.lat_accel_factor);
            tuning.set_friction(applied.friction);
            tuning.set_kp(applied.kp);
            tuning.set_ki(applied.ki);
            tuning.set_kf(applied.kf);
            tuning.set_kd(applied.kd);
            tuning.set_custom_steer_ratio(applied.custom_steer_ratio);
            tuning.set_steer_ratio(applied.steer_ratio);
            tuning.set_steer_actuator_delay(applied.steer_actuator_delay);
            tuning.set_center_to_front_ratio(applied.center_to_front_ratio);
            tuning.set_lat_smooth_sec(applied.lat_smooth_sec);
            tuning.set_lat_accel_offset(applied.lat_accel_offset);
            tuning.set_stiffness_factor(applied.stiffness_factor);
            tuning.set_angle_offset_deg(applied.angle_offset_deg);
            tuning.set_roll(applied.roll);
            tuning.set_live_delay(applied.live_delay);
            tuning.set_nnff(applied.nnff);
            tuning.set_nnff_lite(applied.nnff_lite);
            tuning.set_torque_source(applied.source);
            // Presence marker: a log recorded before this field decodes as 0,
            // and 2 means the PIF shadow group below is written too.
            tuning.set_applied_version(2);
        }
        cs.set_lateral_off_reason(off(command.gate.reason));
        cs.set_lateral_flags(command.gate.flags);
        cs.set_lateral_angle_error_deg(command.gate.angle_error_deg);
        cs.set_lateral_curvature_error(command.gate.curvature_error);
        if let Some(learn) = &command.learn {
            learn_log(learn, cs.reborrow().init_lateral_learn());
        }
        if let Some(event) = &command.event {
            event_log(event, cs.reborrow().init_lateral_event());
        }
    }
    car.get_root::<event::Builder<'_>>()?
        .set_log_mono_time(clock());
    Ok([
        serialize::write_message_to_words(&message),
        serialize::write_message_to_words(&car),
    ])
}
fn write_monitoring_decel(input: &Inputs, mut state: controls_state::Builder<'_>) {
    state.set_force_decel(
        (!input.monitoring_disabled && input.distracted) || input.selfdrive.soft_disabling,
    );
}

/// `ControlsState.lateralLearn`: the shadow learner's frame. Mirrors
/// `pif/log.rs` field by field (see docs/k9-pif-shadow-log.md).
fn learn_log(
    learn: &crate::pif::log::LearnLog,
    mut out: controls_state::lateral_learn::Builder<'_>,
) {
    out.set_mode(learn.mode);
    out.set_mode_epoch(learn.epoch);
    out.set_hold_reason(learn.hold);
    out.set_kp_applied(learn.kp);
    out.set_ki_applied(learn.ki);
    out.set_kf_applied(learn.kf);
    out.set_kd_applied(learn.kd);
    out.set_kp_target(learn.kp_target);
    out.set_ki_target(learn.ki_target);
    out.set_kd_target(learn.kd_target);
    out.set_kf_l(learn.kf_l);
    out.set_kf_m(learn.kf_m);
    out.set_kf_h(learn.kf_h);
    out.set_g_hat_l(learn.g_l);
    out.set_g_hat_m(learn.g_m);
    out.set_g_hat_h(learn.g_h);
    out.set_n_eff_l(learn.n_l);
    out.set_n_eff_m(learn.n_m);
    out.set_n_eff_h(learn.n_h);
    out.set_conf_f(learn.confidence);
    out.set_factor_ref(learn.factor);
    out.set_hunt_score(learn.hunt);
    out.set_under_track(learn.under);
    out.set_kp_cap(learn.kp_cap);
    out.set_bias_e(learn.bias);
    out.set_carry_over(learn.carry);
    out.set_ki_cap(learn.ki_cap);
    out.set_kf_conflict(learn.kf_conflict);
    out.set_kf_at_bound(learn.kf_at_bound);
    out.set_i_high(learn.i_high);
    out.set_authority_short(learn.authority_short);
    out.set_sat_frac_l(learn.sat_l);
    out.set_sat_frac_m(learn.sat_m);
    out.set_sat_frac_h(learn.sat_h);
    out.set_class_a(learn.class_a);
    out.set_class_b(learn.class_b);
    out.set_class_c(learn.class_c);
    out.set_validation_stage(learn.stage);
    out.set_validation_mask(learn.mask);
    out.set_cache_accepted(learn.cache_accepted);
    out.set_cache_reject_reason(learn.cache_reject);
    out.set_dropped_learning_frames(learn.dropped);
    out.set_events_dropped(learn.events_dropped);
    out.set_run_id(learn.run_id);
    out.set_version(crate::pif::log::VERSION);
    out.set_a_yaw(learn.a_yaw);
    out.set_a_des(learn.a_des);
    out.set_yaw_sign(learn.yaw_sign);
    out.set_yaw_agree(learn.yaw_agree);
    out.set_error(learn.error);
    out.set_error_lp(learn.error_lp);
    out.set_u_req(learn.u_req);
    out.set_u_can(learn.u_can);
    out.set_p_term(learn.p);
    out.set_i_term(learn.i);
    out.set_f_term(learn.f);
    out.set_can_raw(learn.can_raw);
    out.set_episodes(learn.episodes);
    out.set_uncertain(learn.uncertain);
    out.set_ki_plateaus(learn.plateaus);
    out.set_kp_windows(learn.windows);
    out.set_yaw_rate(learn.yaw_rate);
    out.set_envelope_alpha(learn.alpha);
    out.set_iv_committed_l(learn.iv_committed[0]);
    out.set_iv_committed_m(learn.iv_committed[1]);
    out.set_iv_committed_h(learn.iv_committed[2]);
    out.set_iv_pending_l(learn.iv_pending[0]);
    out.set_iv_pending_m(learn.iv_pending[1]);
    out.set_iv_pending_h(learn.iv_pending[2]);
    out.set_iv_demand_rejected_l(learn.iv_demand[0]);
    out.set_iv_demand_rejected_m(learn.iv_demand[1]);
    out.set_iv_demand_rejected_h(learn.iv_demand[2]);
    out.set_iv_nonfinite_rejected_l(learn.iv_nonfinite[0]);
    out.set_iv_nonfinite_rejected_m(learn.iv_nonfinite[1]);
    out.set_iv_nonfinite_rejected_h(learn.iv_nonfinite[2]);
    out.set_iv_reject_mask_l(learn.iv_reject[0]);
    out.set_iv_reject_mask_m(learn.iv_reject[1]);
    out.set_iv_reject_mask_h(learn.iv_reject[2]);
    out.set_yaw_sign_switch_count(learn.yaw_switches);
}

/// `ControlsState.lateralEvent`: the sticky pre-event window (mirrors
/// `pif/log.rs`).
fn event_log(
    event: &crate::pif::log::EventLog,
    mut out: controls_state::lateral_event::Builder<'_>,
) {
    out.set_version(crate::pif::log::EVENT_VERSION);
    out.set_event_id(event.id);
    out.set_trigger_mask(event.triggers);
    out.set_peak_window_ms(event.window_ms);
    out.set_peak_torque_req(event.u_req);
    out.set_peak_torque_can(event.u_can);
    out.set_peak_can_rate(event.can_rate);
    out.set_peak_steer_angle(event.angle);
    out.set_peak_steer_rate(event.rate);
    out.set_peak_accel(event.accel);
    out.set_peak_curvature(event.curvature);
    out.set_peak_driver_torque(event.driver_torque);
    out.set_peak_speed(event.speed);
    out.set_t_before(event.t_before);
    out.set_stress_score(event.stress);
    out.set_stress_ref(f32::NAN);
    out.set_envelope_alpha(1.);
    // Stage 2 (envelope caps) does not exist yet: NaN, not a fake zero.
    out.set_cap_kp(f32::NAN);
    out.set_cap_ki(f32::NAN);
    out.set_cap_kf_l(f32::NAN);
    out.set_cap_kf_m(f32::NAN);
    out.set_cap_kf_h(f32::NAN);
    out.set_fallback(false);
    out.set_fallback_reason(0);
    out.set_a_yaw_max(event.a_yaw_max);
    out.set_a_yaw_min(event.a_yaw_min);
    out.set_error_max(event.error_max);
    out.set_error_min(event.error_min);
    out.set_u_req_max(event.u_req_max);
    out.set_u_req_min(event.u_req_min);
    out.set_t_torque_req(event.t_u_req);
    out.set_t_torque_can(event.t_u_can);
    out.set_t_steer_rate(event.t_rate);
    out.set_t_accel(event.t_accel);
    out.set_t_driver_torque(event.t_driver);
    out.set_t_error(event.t_error);
    out.set_t_a_yaw(event.t_a_yaw);
    out.set_hold_reason(event.hold);
    out.set_sat_frac(event.sat_fraction);
}

fn lateral(
    controls: &Controls,
    log: &Log,
    builder: controls_state::lateral_control_state::Builder<'_>,
) {
    if controls.config.angle {
        let mut out = builder.init_angle_state();
        out.set_active(log.active);
        out.set_steering_angle_deg(log.angle as f32);
        out.set_steering_angle_desired_deg(log.desired as f32);
        out.set_saturated(log.saturated);
    } else if controls.lateral.torque.is_some() {
        let mut out = builder.init_torque_state();
        out.set_active(log.active);
        out.set_error(log.error as f32);
        out.set_p(log.p as f32);
        out.set_i(log.i as f32);
        out.set_d(log.d as f32);
        out.set_f(log.f as f32);
        out.set_output(log.output as f32);
        out.set_actual_lateral_accel(log.actual_accel as f32);
        out.set_desired_lateral_accel(log.desired_accel as f32);
        out.set_effective_lat_accel_factor(log.effective_lat_accel_factor as f32);
        out.set_display_lat_accel_factor(log.display_lat_accel_factor as f32);
        out.set_saturated(log.saturated);
    } else {
        let mut out = builder.init_pid_state();
        out.set_active(log.active);
        out.set_steering_angle_deg(log.angle as f32);
        out.set_steering_rate_deg(log.rate as f32);
        out.set_steering_angle_desired_deg(log.desired as f32);
        out.set_angle_error(log.error as f32);
        out.set_p(log.p as f32);
        out.set_i(log.i as f32);
        out.set_f(log.f as f32);
        out.set_output(log.output as f32);
        out.set_saturated(log.saturated);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn monitoring_force_decel_packet_respects_published_disable_and_soft_disabling() {
        for disabled in [false, true] {
            for distracted in [false, true] {
                for soft in [false, true] {
                    let input = Inputs {
                        monitoring_disabled: disabled,
                        distracted,
                        selfdrive: crate::inputs::Selfdrive {
                            soft_disabling: soft,
                            ..Default::default()
                        },
                        ..Inputs::default()
                    };
                    let mut message = Builder::new_default();
                    let event = message.init_root::<event::Builder>();
                    write_monitoring_decel(&input, event.init_controls_state());
                    let bytes = serialize::write_message_to_words(&message);
                    let reader =
                        serialize::read_message(bytes.as_slice(), Default::default()).unwrap();
                    let event = reader.get_root::<event::Reader>().unwrap();
                    let event::ControlsState(state) = event.which().unwrap() else {
                        panic!("wrong event")
                    };
                    assert_eq!(
                        state.unwrap().get_force_decel(),
                        (!disabled && distracted) || soft
                    );
                }
            }
        }
    }
}
