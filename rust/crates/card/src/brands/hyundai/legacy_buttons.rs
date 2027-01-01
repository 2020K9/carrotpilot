use super::{
    parameters::setting_int,
    parser_inputs::Channel,
    state::State,
    state_fields::{buttons, byte, extend, CRUISE_BUTTONS},
    Error,
};
use openpilot_cereal::car_capnp::car_state::button_event::Type;

pub fn update(state: &mut State, now: u64) -> Result<Vec<(bool, Type)>, Error> {
    let previous = state.cruise_buttons.back().copied().ok_or(Error::Numeric)?;
    let previous_main = state.main_buttons.back().copied().ok_or(Error::Numeric)?;
    let cruise = if (state.capabilities.alt_lfa_button
        && state
            .inputs
            .signal(Channel::Pt, "CRUISE_BUTTON_LFA", "CruiseSwLfa", now)?
            > 0.)
        || (state.capabilities.lfa_button
            && state
                .inputs
                .signal(Channel::Pt, "BCM_PO_11", "LFA_Pressed", now)?
                == 1.)
    {
        vec![5]
    } else if state.capabilities.alt_cruise_button {
        vec![byte(state.inputs.signal(
            Channel::Pt,
            "CRUISE_BUTTON_ALT",
            "CruiseSwState",
            now,
        )?)?]
    } else {
        state
            .inputs
            .all(Channel::Pt, "CLU11", "CF_Clu_CruiseSwState", now)?
            .into_iter()
            .map(byte)
            .collect::<Result<Vec<_>, _>>()?
    };
    extend(&mut state.cruise_buttons, cruise);
    let main = if state.capabilities.alt_cruise_button {
        state
            .inputs
            .all(Channel::Pt, "CRUISE_BUTTON_ALT", "CruiseSwMain", now)?
    } else {
        state
            .inputs
            .all(Channel::Pt, "CLU11", "CF_Clu_CruiseSwMain", now)?
    };
    extend(
        &mut state.main_buttons,
        main.into_iter().map(byte).collect::<Result<Vec<_>, _>>()?,
    );
    let current = state.cruise_buttons.back().copied().ok_or(Error::Numeric)?;
    let current_main = state.main_buttons.back().copied().ok_or(Error::Numeric)?;
    let mut events = buttons(current, previous, CRUISE_BUTTONS);
    events.extend(buttons(
        current_main,
        previous_main,
        &[(1, Type::MainCruise)],
    ));
    state
        .inputs
        .captures
        .insert("mdps12", (Channel::Pt, "MDPS12"));
    // ModeLimiterSync (carrot 0eab2b9146): on legacy CAN with openpilot
    // longitudinal, a MODE press that selects the stock limiter also turns
    // cruise main off. Track the edge even when main wins, so a held switch
    // cannot cancel on the next frame.
    let mut limiter_pressed = false;
    if state.config.longitudinal && !state.capabilities.alt_cruise_button {
        let values = state
            .inputs
            .all(Channel::Pt, "CLU11", "CF_Clu_SldMainSW", now)?;
        let mut down = state.sld_main_down;
        let edge = limiter_edge(&values, &mut down);
        state.sld_main_down = down;
        // Read on the press itself, so a saved change applies to the next MODE
        // press without restarting card and without polling the disk.
        limiter_pressed = edge && setting_int(&state.settings, "ModeLimiterSync")? == 1;
    }
    if previous_main == 0 && current_main != 0 {
        state.main_enabled = !state.main_enabled;
    } else if limiter_pressed {
        state.main_enabled = false;
    }
    Ok(events)
}

/// `CF_Clu_SldMainSW` rising edge across every value in the frame (carrot's
/// `for value in cp.vl_all["CLU11"]["CF_Clu_SldMainSW"]`).
pub fn limiter_edge(values: &[f64], down: &mut bool) -> bool {
    let mut pressed = false;
    for value in values {
        let now_down = *value != 0.;
        pressed |= now_down && !*down;
        *down = now_down;
    }
    pressed
}

#[cfg(test)]
mod tests {
    use super::limiter_edge;

    #[test]
    fn a_rising_limiter_switch_presses_once() {
        let mut down = false;
        assert!(limiter_edge(&[1.], &mut down));
        assert!(down);
        // Held: no second press.
        assert!(!limiter_edge(&[1., 1.], &mut down));
        assert!(!limiter_edge(&[0.], &mut down));
        assert!(!down);
        // A release and press in one frame is a new press.
        assert!(limiter_edge(&[0., 1.], &mut down));
        // The last value wins for the next frame's state.
        assert!(!limiter_edge(&[1., 0.], &mut down));
        assert!(!down);
        assert!(limiter_edge(&[1.], &mut down));
    }
}
