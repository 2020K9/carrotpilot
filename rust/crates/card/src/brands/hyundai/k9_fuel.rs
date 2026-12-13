//! K9 (2020 RJ, LEGACY CAN) fuel level for `carState.fuelGauge`, read in card from raw CLU13 frames.
//!
//! Ported from `carrot-wip` `openpilot/selfdrive/car/k9_fuel.py`. Logs 10/22..11/06: CLU13 `0x50C` on
//! bus 0 at 10 Hz. `CF_Clu_FuelDispLvl` (bits 18..22) is always 0 on the K9, so the fraction comes from
//! `CF_Clu_DTE` (bits 24..33, km to empty) over an assumed full-tank range. Estimate, not a tank sensor.
//! Raw bytes only: no parser message, no CAN validity check, nothing sent, other cars untouched.
use openpilot_can::Packet;

pub const CLU13_ADDR: u32 = 0x50C;
pub const CLU13_BUS: u8 = 0;
pub const DTE_FULL_KM: f64 = 600.0;
pub const DTE_INVALID: u32 = 1023;

/// Tank fraction from one CLU13 payload, or `None` when the frame carries no usable value.
pub fn clu13_fuel_gauge(data: &[u8]) -> Option<f32> {
    if data.len() < 5 {
        return None;
    }
    let raw = data[..5]
        .iter()
        .rev()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
    let lvl = ((raw >> 18) & 0x1F) as f64;
    let dte = ((raw >> 24) & 0x3FF) as f64;
    if lvl > 0. {
        return Some((lvl / 31.).min(1.) as f32);
    }
    if dte > 0. && dte < f64::from(DTE_INVALID) {
        return Some((dte / DTE_FULL_KM).min(1.) as f32);
    }
    None
}

/// Last usable K9 tank fraction; a dropped or unusable frame keeps the previous one.
pub struct K9Fuel {
    enabled: bool,
    gauge: Option<f32>,
}

impl K9Fuel {
    pub fn new(candidate: &str) -> Self {
        Self {
            enabled: candidate == "KIA_K9",
            gauge: None,
        }
    }

    /// Read CLU13 from this step's frames. Only bus-0 `0x50C`, and only on the K9.
    pub fn observe(&mut self, packets: &[Packet]) {
        if !self.enabled {
            return;
        }
        for packet in packets {
            for frame in &packet.frames {
                if frame.address != CLU13_ADDR || frame.bus != CLU13_BUS {
                    continue;
                }
                if let Some(gauge) = clu13_fuel_gauge(&frame.data) {
                    self.gauge = Some(gauge);
                }
            }
        }
    }

    pub fn gauge(&self) -> Option<f32> {
        self.gauge
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_can::Frame;

    fn payload(level: u32, dte: u32) -> Vec<u8> {
        let raw = (u64::from(level) << 18) | (u64::from(dte) << 24);
        raw.to_le_bytes()[..5].to_vec()
    }

    fn packet(address: u32, bus: u8, data: Vec<u8>) -> Packet {
        Packet {
            mono_time: 0,
            frames: vec![Frame { address, data, bus }],
        }
    }

    fn assert_close(actual: Option<f32>, expected: f64) {
        let actual = f64::from(actual.expect("expected a tank fraction"));
        assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
    }

    #[test]
    fn real_frame_dte_gives_fraction() {
        // real 11/06 payload start: DTE 404 km, level 0
        assert_close(
            clu13_fuel_gauge(&[0x00, 0x00, 0x00, 0x94, 0x01]),
            404. / DTE_FULL_KM,
        );
        // real 10/22 payload start: DTE 27 km with the low-fuel lamp on
        assert_close(
            clu13_fuel_gauge(&[0x01, 0x00, 0x00, 0x1B, 0x00]),
            27. / DTE_FULL_KM,
        );
        // the two values seen on the park screen: 62% / 374 km and 68% / 405 km
        assert_close(clu13_fuel_gauge(&payload(0, 374)), 374. / 600.);
        assert_close(clu13_fuel_gauge(&payload(0, 405)), 405. / 600.);
        assert!(
            (f64::from(clu13_fuel_gauge(&payload(0, 405)).unwrap()) * 100. - 67.5).abs() < 1e-3
        );
    }

    #[test]
    fn fuel_level_wins_when_a_car_fills_it() {
        assert_close(clu13_fuel_gauge(&payload(16, 404)), 16. / 31.);
        assert_close(clu13_fuel_gauge(&payload(31, 0)), 1.);
    }

    #[test]
    fn unknown_dte_is_ignored() {
        assert_eq!(clu13_fuel_gauge(&payload(0, 0)), None);
        assert_eq!(clu13_fuel_gauge(&payload(0, 1023)), None);
        assert_eq!(clu13_fuel_gauge(&[0x00, 0x00]), None);
    }

    #[test]
    fn full_dte_is_clamped() {
        assert_close(clu13_fuel_gauge(&payload(0, 600)), 1.);
        assert_close(clu13_fuel_gauge(&payload(0, 601)), 1.);
        assert_close(clu13_fuel_gauge(&payload(0, 1022)), 1.);
        assert_close(clu13_fuel_gauge(&payload(0, 1)), 1. / DTE_FULL_KM);
    }

    #[test]
    fn only_bus0_clu13_on_the_k9_sets_the_gauge() {
        let mut fuel = K9Fuel::new("KIA_K9");
        // radar 0x50C on bus 1 and a neighbouring address are not fuel
        fuel.observe(&[packet(CLU13_ADDR, 1, payload(0, 374))]);
        fuel.observe(&[packet(0x50B, 0, payload(0, 374))]);
        assert_eq!(fuel.gauge(), None);
        fuel.observe(&[packet(CLU13_ADDR, 0, payload(0, 404))]);
        assert_close(fuel.gauge(), 404. / DTE_FULL_KM);
    }

    #[test]
    fn dropped_or_unusable_frame_keeps_the_last_value() {
        let mut fuel = K9Fuel::new("KIA_K9");
        fuel.observe(&[packet(CLU13_ADDR, 0, payload(0, 374))]);
        assert_close(fuel.gauge(), 374. / DTE_FULL_KM);
        for step in [
            Vec::new(),
            vec![packet(0x391, 0, vec![0; 8])],
            vec![packet(CLU13_ADDR, 0, payload(0, 1023))],
            vec![packet(CLU13_ADDR, 0, payload(0, 0))],
            vec![packet(CLU13_ADDR, 0, vec![0x00, 0x00])],
        ] {
            fuel.observe(&step);
            assert_close(fuel.gauge(), 374. / DTE_FULL_KM);
        }
        // a later good frame replaces the held value
        fuel.observe(&[packet(CLU13_ADDR, 0, payload(0, 405))]);
        assert_close(fuel.gauge(), 405. / DTE_FULL_KM);
    }

    #[test]
    fn last_valid_frame_in_a_batch_wins() {
        let mut fuel = K9Fuel::new("KIA_K9");
        fuel.observe(&[packet(CLU13_ADDR, 0, payload(0, 374))]);
        let mut two = packet(CLU13_ADDR, 0, payload(0, 374));
        two.frames.push(openpilot_can::Frame {
            address: CLU13_ADDR,
            data: payload(0, 1023),
            bus: 0,
        });
        fuel.observe(&[two]);
        assert_close(fuel.gauge(), 374. / DTE_FULL_KM);
    }

    #[test]
    fn other_hyundais_are_untouched() {
        for candidate in ["KIA_K7", "HYUNDAI_SONATA", ""] {
            let mut fuel = K9Fuel::new(candidate);
            fuel.observe(&[packet(CLU13_ADDR, 0, payload(0, 404))]);
            assert_eq!(fuel.gauge(), None, "{candidate}");
        }
    }
}
