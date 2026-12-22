//! Adapter from the card's capnp topics to `openpilot_control_policy::lead_entry`.
use crate::core::Error;
use openpilot_cereal::{
    car_capnp::car_state::{self, GearShifter},
    log_capnp::{event, longitudinal_plan::LongitudinalPlanSource},
};
use openpilot_control_policy::lead_entry::{
    CarState as EntryCar, Plan as EntryPlan, PlanSource, Radar as EntryRadar, RadarErrors,
    RadarLead,
};
use openpilot_messaging::state::State;

pub(super) struct EntryInputs {
    pub car: EntryCar,
    pub radar: EntryRadar,
    pub plan: EntryPlan,
    pub radar_stamp_ns: u64,
    /// radarState and longitudinalPlan alive, valid and within 120 ms.
    pub fresh: bool,
    /// carControl alive, valid and within 120 ms (`entry_fresh`).
    pub car_control_fresh: bool,
}

fn fresh(topic: &openpilot_messaging::state::Topic, now: f64) -> bool {
    topic.alive
        && topic.valid
        && (0. ..=0.12).contains(&(now - topic.receive_time))
        && (0. ..=0.12).contains(&(now - topic.log_mono_time as f64 * 1e-9))
}

pub(super) fn inputs(
    cs: car_state::Reader<'_>,
    sm: &State,
    now: f64,
) -> Result<EntryInputs, Error> {
    let control = sm.topic("carControl")?;
    let radar_topic = sm.topic("radarState")?;
    let plan_topic = sm.topic("longitudinalPlan")?;
    let event::Which::RadarState(radar) = radar_topic.event()?.which()? else {
        return Err(Error::Event("radarState"));
    };
    let radar = radar?;
    let event::Which::LongitudinalPlan(plan) = plan_topic.event()?.which()? else {
        return Err(Error::Event("longitudinalPlan"));
    };
    let plan = plan?;
    let lead = radar.get_lead_one()?;
    let radar_lead = RadarLead {
        status: lead.get_status(),
        radar: lead.get_radar(),
        radar_track_id: lead.get_radar_track_id(),
        model_prob: f64::from(lead.get_model_prob()),
        y_rel: f64::from(lead.get_y_rel()),
        a_lead_k: f64::from(lead.get_a_lead_k()),
        v_lead: f64::from(lead.get_v_lead()),
        v_rel: f64::from(lead.get_v_rel()),
        d_rel: f64::from(lead.get_d_rel()),
    };
    let errors = radar.get_radar_errors()?;
    let source = match plan.get_longitudinal_plan_source() {
        Ok(LongitudinalPlanSource::Lead0) => PlanSource::Lead0,
        Ok(LongitudinalPlanSource::Cruise) => PlanSource::Cruise,
        _ => PlanSource::Other,
    };
    let cruise = cs.get_cruise_state()?;
    let car = EntryCar {
        v_ego: f64::from(cs.get_v_ego()),
        a_ego: f64::from(cs.get_a_ego()),
        can_valid: cs.get_can_valid(),
        drive: cs.get_gear_shifter() == Ok(GearShifter::Drive),
        cruise_available: cruise.get_available(),
        cruise_standstill: cruise.get_standstill(),
        gas_pressed: cs.get_gas_pressed(),
        brake_pressed: cs.get_brake_pressed(),
        standstill: cs.get_standstill(),
        brake_hold_active: cs.get_brake_hold_active(),
        parking_brake: cs.get_parking_brake(),
        soft_hold_active: cs.get_soft_hold_active() > 0,
        stock_aeb: cs.get_stock_aeb(),
        stock_fcw: cs.get_stock_fcw(),
        acc_faulted: cs.get_acc_faulted(),
        door_open: cs.get_door_open(),
        seatbelt_unlatched: cs.get_seatbelt_unlatched(),
        carrot_cruise: cs.get_carrot_cruise() > 0,
        left_blinker: cs.get_left_blinker(),
        right_blinker: cs.get_right_blinker(),
        steering_pressed: cs.get_steering_pressed(),
        button_events: cs.get_button_events()?.len() > 0,
        steering_angle_deg: f64::from(cs.get_steering_angle_deg()),
        activate_cruise: i32::from(cs.get_activate_cruise()),
    };
    Ok(EntryInputs {
        car,
        radar: EntryRadar {
            lead: radar_lead,
            lead_two_status: radar.get_lead_two()?.get_status(),
            cut_in_risk_status: radar.get_lead_cut_in_risk()?.get_status(),
            leads_cut_in: radar.get_leads_cut_in()?.len() > 0,
            errors: RadarErrors {
                can_error: errors.get_can_error(),
                radar_fault: errors.get_radar_fault(),
                wrong_config: errors.get_wrong_config(),
                radar_unavailable_temporary: errors.get_radar_unavailable_temporary(),
            },
        },
        plan: EntryPlan {
            desired_distance: f64::from(plan.get_desired_distance()),
            source,
            x_state: plan.get_x_state(),
            signal_assist_action: i32::from(plan.get_signal_assist_action()),
            signal_observation_color: plan.get_signal_observation_color(),
            should_stop: plan.get_should_stop(),
            fcw: plan.get_fcw(),
        },
        radar_stamp_ns: radar_topic.log_mono_time,
        fresh: fresh(&radar_topic, now) && fresh(&plan_topic, now),
        car_control_fresh: fresh(&control, now),
    })
}
