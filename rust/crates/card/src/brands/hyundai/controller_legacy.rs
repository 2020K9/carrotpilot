use super::{
    controller::Controller,
    controller_control::Command,
    flags as f,
    legacy_acc::{self, LegacyAccInput, LegacySccMessages},
    legacy_steering::{self, LkasInput},
    parameters::setting_int,
    state::State,
    wire::Values,
    Error,
};
use openpilot_can::Frame;
use openpilot_cereal::car_capnp::{car_control, car_state};
use std::collections::BTreeMap;

pub fn messages(
    controller: &mut Controller,
    input: (car_control::Reader<'_>, &mut State),
    context: (&Command, &BTreeMap<&str, Values>),
) -> Result<Vec<Frame>, Error> {
    let (cc, state) = input;
    let (command, captures) = context;
    let c = controller;
    let config = &state.config;
    let cs = state.out.get_root_as_reader::<car_state::Reader<'_>>()?;
    let hud = cc.get_hud_control()?;
    // NaviLimitDisplay: computed once for both the 50 Hz SCC11 and 20 Hz
    // LFAHDA_MFC outputs (carrot carcontroller.py). The car layout is fixed in
    // ext_flags; the option itself is read live here so turning it off or on
    // changes the very next SCC11/LFAHDA_MFC frame without a restart. Off
    // returns (0, None), which leaves the radar's SCC11 value untouched.
    let navi_enabled = config.ext_flags & f::ext::NAVI_LIMIT_DISPLAY != 0
        && setting_int(&state.settings, "NaviLimitDisplay")? == 1
        && config.flags & f::CAMERA_SCC != 0
        && config.flags & f::SEND_LFA != 0
        && config.longitudinal
        && c.pedal.is_none();
    let (hda_set_speed, camera_act) = if navi_enabled {
        let input = super::legacy_navi_limit::DisplayInput {
            enabled: cc.get_enabled(),
            can_valid: cs.get_can_valid(),
            can_timeout: cs.get_can_timeout(),
            cruise_available: cs.get_cruise_state()?.get_available(),
            camera_act: captures
                .get("scc11")
                .and_then(|values| values.get("Navi_SCC_Camera_Act").copied()),
            is_metric: state.metric,
            driver_set: state.speedcam_v_cruise,
            shown: command.speed,
            speed_limit: f64::from(cs.get_speed_limit()),
            speed_limit_distance: f64::from(cs.get_speed_limit_distance()),
            v_ego_cluster: f64::from(cs.get_v_ego_cluster()),
            active_carrot: hud.get_active_carrot(),
        };
        state.navi_limit.display(&input)
    } else {
        (0, None)
    };
    let mut result = Vec::new();
    if let Some(lkas) = captures.get("lkas11") {
        if c.lkas_active {
            result.push(legacy_steering::lkas(
                &mut c.writer,
                &LkasInput {
                    candidate: &config.candidate,
                    flags: config.flags,
                    frame: c.frame,
                    dm_alert: hud.get_driver_monitoring_alert(),
                    torque: command.torque,
                    steer_req: command.request,
                    torque_fault: cc.get_lat_active() && !command.request,
                    sys_warning: command.warning,
                    sys_state: command.sys_state,
                    enabled: cc.get_enabled(),
                    left_lane: hud.get_left_lane_visible(),
                    right_lane: hud.get_right_lane_visible(),
                    left_depart: command.lane_warning[0],
                    right_depart: command.lane_warning[1],
                    ldws_car: c.settings.ldws,
                },
                lkas,
            )?);
        }
        c.lkas_active = true;
    }
    if !config.longitudinal {
        result.extend(c.buttons.messages(
            &mut c.writer,
            (cc, state),
            (&c.settings, c.frame, captures),
        )?);
    }
    if matches!(
        config.candidate.as_str(),
        "GENESIS_G90"
            | "GENESIS_G90_2019"
            | "KIA_K9"
            | "KIA_K7"
            | "KIA_K7_PE"
            | "KIA_K7_HEV"
            | "KIA_K7_HEV_PE"
    ) {
        if let Some(mdps) = captures.get("mdps12") {
            let mut mdps = mdps.clone();
            result.push(legacy_steering::mdps(&mut c.writer, &mut mdps, c.frame)?);
        }
    }
    if c.frame.is_multiple_of(2) && config.longitudinal && c.pedal.is_none() {
        c.jerk((cc, state), command)?;
        let i = LegacyAccInput {
            enabled: cc.get_enabled(),
            accel: command.accel,
            index: c.frame / 2,
            gap: f64::from(hud.get_lead_distance_bars()),
            lead_visible: hud.get_lead_visible(),
            lead_distance: f64::from(hud.get_lead_distance()),
            lead_speed: f64::from(hud.get_lead_rel_speed()),
            set_speed: command.speed,
            stopping: command.stopping,
            long_override: cc.get_cruise_control()?.get_override(),
            available: cs.get_cruise_state()?.get_available(),
            brake_hold: cs.get_brake_hold_active(),
            brake_pressed: cs.get_brake_pressed(),
            paddle: state.paddle,
            soft_hold: u8::try_from(state.soft_hold).map_err(|_| Error::Numeric)?,
            soft_hold_mode: c.settings.soft_hold_mode,
            carrot_cruise: c.jerk.carrot_cruise,
            carrot_accel: c.jerk.carrot_accel,
            band_upper: c.jerk.band_upper,
            band_lower: c.jerk.band_lower,
            jerk_u: c.jerk.jerk_u,
            jerk_l: c.jerk.jerk_l,
            use_fca: config.flags & f::USE_FCA != 0,
            flags: config.flags,
            casper_fca: config.candidate == "HYUNDAI_CASPER_EV",
            camera_act,
        };
        let source = if config.flags & f::CAMERA_SCC != 0 {
            Some(LegacySccMessages {
                scc11: captures.get("scc11"),
                scc12: captures.get("scc12"),
                scc14: captures.get("scc14"),
                fca11: captures.get("fca11"),
            })
        } else {
            None
        };
        result.extend(legacy_acc::commands(&mut c.writer, &i, source)?);
    }
    if c.frame.is_multiple_of(5) && config.flags & f::SEND_LFA != 0 {
        result.push(legacy_steering::lfa_mfc(
            &mut c.writer,
            [cc.get_lat_active(), cc.get_enabled(), c.steering.blink],
            hud.get_active_carrot(),
            hud.get_driver_monitoring_alert(),
            hda_set_speed,
        )?);
    }
    if c.frame.is_multiple_of(20)
        && config.longitudinal
        && config.flags & f::CAMERA_SCC == 0
        && c.pedal.is_none()
    {
        result.extend(legacy_acc::options(&mut c.writer, config.flags)?);
    }
    if c.frame.is_multiple_of(50)
        && config.longitudinal
        && config.flags & f::CAMERA_SCC == 0
        && c.pedal.is_none()
    {
        result.push(legacy_acc::radar_option(&mut c.writer)?);
    }
    if let Some(pedal) = &mut c.pedal {
        let active = cc.get_long_active()
            && !state.pedal_cruise_blocked
            && !state.pedal.faulted()
            && !cc.get_cruise_control()?.get_override()
            && !cs.get_gas_pressed()
            && !cs.get_brake_pressed();
        if let Some(frame) = pedal.update(
            c.frame,
            active,
            command.accel,
            f64::from(cs.get_v_ego()),
            f64::from(hud.get_set_speed()),
        )? {
            result.push(frame);
        }
    }
    Ok(result)
}
