use super::{corner::Corner, Hyundai};
use crate::{base::Base, data::Data, integer_set::IntegerSet, Error};
use openpilot_can::Packet;

/// State of the legacy Mando 32/64-slot radar scan detection.
#[derive(Clone, Default)]
pub struct MandoScan {
    scan_start: Option<u64>,
    scan_ids: IntegerSet,
    tail_since: Option<u64>,
}

impl MandoScan {
    const HALF_PERIOD_NS: u64 = 25_000_000;

    /// `updated`: slots seen in this CAN batch; `trigger`/`required`: the
    /// radar's current trigger address and required slot count; `updated_tracks`:
    /// the slots accumulated for the next publication. Returns
    /// `(ready, upper_bank_detected)`.
    #[allow(clippy::too_many_arguments)]
    pub fn tracks_ready(
        &mut self,
        mut updated: IntegerSet,
        now: u64,
        start_addr: u32,
        trigger: &mut u32,
        required: &mut u32,
        updated_tracks: &mut IntegerSet,
        timestamp: impl Fn(u32) -> Option<u64>,
        state_timeout: impl Fn(u32) -> f64,
        lower_timeout: f64,
    ) -> (bool, bool) {
        let lower_end = start_addr + 32 - 1;
        let upper_end = start_addr + 64 - 1;
        let mut detected = false;
        if updated.contains(start_addr) {
            if let Some(start) = timestamp(start_addr) {
                self.scan_start = Some(start);
                // A delayed card batch may contain the previous tail before
                // this scan.
                updated = IntegerSet::from_arrivals(updated.iter().filter(|address| {
                    timestamp(*address).is_some_and(|t| t >= start)
                }));
                self.scan_ids.clear();
                updated_tracks.clear();
                self.tail_since = None;
            }
        }

        if *trigger == lower_end {
            updated_tracks.merge(&updated);
            let ready = updated.contains(lower_end);
            if self.scan_start.is_some() {
                for address in updated.iter() {
                    self.scan_ids.insert(address);
                }
                let scan_complete = self.scan_ids.iter().count() == 64;
                let upper_fresh = timestamp(upper_end)
                    .zip(self.scan_start)
                    .is_some_and(|(upper, start)| {
                        upper >= start && upper - start <= Self::HALF_PERIOD_NS
                    });
                if updated.contains(upper_end) && scan_complete && upper_fresh {
                    *trigger = upper_end;
                    *required = 64;
                    detected = true;
                    let _ = (state_timeout, lower_timeout);
                    if !ready {
                        // The lower half was already published. Never emit a
                        // second scan.
                        updated_tracks.clear();
                    }
                }
            }
            return (ready, detected);
        }

        if updated.contains(lower_end)
            || (self.tail_since.is_none() && updated.iter().any(|a| a <= lower_end))
        {
            self.tail_since = Some(now);
        }
        let Some(tail_since) = self.tail_since else {
            return (false, false);
        };
        updated_tracks.merge(&updated);
        if !updated.contains(upper_end) && now - tail_since < Self::HALF_PERIOD_NS {
            return (false, false);
        }
        // A lost terminal frame must not stall the entire radar stream.
        self.tail_since = None;
        (true, false)
    }
}

impl Hyundai {
    pub fn update(&mut self, base: &mut Base, packets: &[Packet]) -> Result<Option<Data>, Error> {
        base.frame += 1;
        if self.radar_off_can
            || (self.bosch.is_none()
                && self.rcp_tracks.is_none()
                && self.rcp_scc.is_none()
                && self.rcp_corner_objects.is_none()
                && self.rcp_corner_objects_180.is_none())
        {
            return Ok(base.fallback());
        }
        if let Some(reader) = &mut self.rcp_scc {
            reader.update(packets, &mut self.updated_scc)?;
        }
        let mut track_ready = if let Some(bosch) = self.bosch.as_mut() {
            bosch.update(base.v_ego, packets, || {
                let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
                time.tv_sec * 1_000_000_000 + time.tv_nsec
            })?
        } else {
            false
        };
        if self.radar_tracks {
            let fresh = if let Some(reader) = &mut self.rcp_tracks {
                let mut fresh = IntegerSet::default();
                reader.update(packets, &mut fresh)?;
                Some(fresh)
            } else {
                None
            };
            if let Some(fresh) = fresh {
                if !self.canfd && !self.radar_group4 {
                    if let Some(last) = packets.last() {
                        track_ready = self.mando_tracks_ready(fresh, last.mono_time);
                    }
                } else {
                    self.updated_tracks.merge(&fresh);
                    track_ready = self.updated_tracks.contains(self.trigger_msg_tracks);
                }
            }
        }
        let mut corner_ready = false;
        if let Some(reader) = &mut self.rcp_corner_objects {
            reader.update(packets, &mut self.updated_corner_objects)?;
            corner_ready = self
                .updated_corner_objects
                .contains(self.trigger_msg_corner_objects);
        }
        let mut corner_180_ready = false;
        if let Some(reader) = &mut self.rcp_corner_objects_180 {
            reader.update(packets, &mut self.updated_corner_objects_180)?;
            corner_180_ready = self
                .updated_corner_objects_180
                .contains(self.trigger_msg_corner_objects_180);
        }
        let scc_ready = (!self.radar_tracks || self.bosch.is_some())
            && base.frame.is_multiple_of(5)
            && self.rcp_scc.is_some();
        if track_ready && self.rcp_tracks.is_some() {
            self.update_front(base)?;
            self.updated_tracks.clear();
        }
        if corner_ready {
            self.update_corner(base, Corner::Radar235)?;
            self.corner_object_missed_updates = 0;
            self.updated_corner_objects.clear();
        }
        if corner_180_ready {
            self.update_corner(base, Corner::Radar180)?;
            self.corner_object_180_missed_updates = 0;
            self.updated_corner_objects_180.clear();
        }
        let bosch_front_only = self.bosch.is_some() && self.radar_track_mode == 1;
        let publish_ready = if bosch_front_only {
            base.frame.is_multiple_of(5)
        } else if self.bosch.is_some() {
            scc_ready
        } else {
            track_ready || scc_ready
        };
        if !publish_ready {
            return Ok(None);
        }
        if self.rcp_scc.is_some() {
            self.update_scc(base)?;
        }
        if self.rcp_corner_objects.is_some() {
            if !self.updated_corner_objects.is_empty() {
                self.update_corner(base, Corner::Radar235)?;
                self.corner_object_missed_updates = 0;
            } else {
                self.corner_object_missed_updates += 1;
                if self.corner_object_missed_updates > 10 {
                    self.clear_corner(base, Corner::Radar235)?;
                }
            }
        }
        if self.rcp_corner_objects_180.is_some() {
            if !self.updated_corner_objects_180.is_empty() {
                self.update_corner(base, Corner::Radar180)?;
                self.corner_object_180_missed_updates = 0;
            } else {
                self.corner_object_180_missed_updates += 1;
                if self.corner_object_180_missed_updates > 10 {
                    self.clear_corner(base, Corner::Radar180)?;
                }
            }
        }
        self.updated_scc.clear();
        self.updated_corner_objects.clear();
        self.updated_corner_objects_180.clear();
        self.updated_corner_objects_430.clear();
        let mut data = Data::default();
        data.errors.wrong_config = self.bosch.as_ref().is_some_and(|b| b.provider.wrong_config);
        let parser_error = (self.radar_tracks
            && self
                .rcp_tracks
                .as_mut()
                .is_some_and(|reader| !reader.parser.can_valid()))
            || (!bosch_front_only
                && !self.corner_objects_available
                && self
                    .rcp_scc
                    .as_mut()
                    .is_some_and(|reader| !reader.parser.can_valid()))
            || self
                .rcp_corner_objects
                .as_mut()
                .is_some_and(|reader| !reader.parser.can_valid())
            || self
                .rcp_corner_objects_180
                .as_mut()
                .is_some_and(|reader| !reader.parser.can_valid());
        data.errors.can_error =
            self.bosch.as_ref().is_some_and(|b| b.provider.can_error) || parser_error;
        data.points_present = true;
        data.points = base
            .pts
            .values()
            .filter(|point| point.measured)
            .cloned()
            .collect();
        Ok(Some(data))
    }

    /// Legacy Mando radar: detect a complete 64-slot scan (which may straddle
    /// two CAN batches) and switch to publishing when its upper tail arrives.
    /// Until then keep the 32-slot timing so a 32-slot radar stays compatible.
    /// Ported from ajouatom/openpilot `2295889e66` (radar_interface.py).
    fn mando_tracks_ready(&mut self, updated: IntegerSet, now: u64) -> bool {
        let lower_end = self.radar_start_addr + 32 - 1;
        let lower_timeout = self.rcp_tracks.as_ref().map_or(0., |reader| {
            reader
                .parser
                .states
                .get(&lower_end)
                .map_or(0., |state| state.timeout_threshold)
        });
        let (ready, detected) = self.mando.tracks_ready(
            updated,
            now,
            self.radar_start_addr,
            &mut self.trigger_msg_tracks,
            &mut self.radar_required_msg_count,
            &mut self.updated_tracks,
            |address| {
                self.rcp_tracks.as_ref().and_then(|reader| {
                    reader
                        .parser
                        .states
                        .get(&address)
                        .and_then(|state| state.timestamps.back().copied())
                })
            },
            |address| {
                self.rcp_tracks.as_ref().map_or(0., |reader| {
                    reader
                        .parser
                        .states
                        .get(&address)
                        .map_or(0., |state| state.timeout_threshold)
                })
            },
            lower_timeout,
        );
        if detected {
            let upper_end = self.radar_start_addr + 64 - 1;
            if let Some(reader) = &mut self.rcp_tracks {
                for address in (lower_end + 1)..=upper_end {
                    if let Some(state) = reader.parser.states.get_mut(&address) {
                        state.ignore_alive = false;
                        state.frequency = 20.;
                        state.timeout_threshold = lower_timeout;
                    }
                }
            }
        }
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::MandoScan;
    use crate::integer_set::IntegerSet;
    use std::collections::BTreeMap;

    fn set(addresses: impl IntoIterator<Item = u32>) -> IntegerSet {
        IntegerSet::from_arrivals(addresses)
    }

    fn full_scan(t: u64, tail: bool) -> BTreeMap<u32, u64> {
        let mut ts = BTreeMap::new();
        for address in 0x500..0x520 {
            ts.insert(address, t);
        }
        for address in 0x520..0x53F {
            ts.insert(address, t + 5_000_000);
        }
        if tail {
            ts.insert(0x53F, t + 10_000_000);
        }
        ts
    }

    #[test]
    fn a_full_scan_enables_the_upper_bank_once() {
        let mut mando = MandoScan::default();
        let mut trigger = 0x51F;
        let mut required = 32;
        let mut updated_tracks = IntegerSet::default();
        let ts = full_scan(0, true);
        let fresh = set((0x500..=0x53F).collect::<Vec<_>>());
        let (ready, detected) = mando.tracks_ready(
            fresh,
            0,
            attempt_start(&mut trigger),
            &mut trigger,
            &mut required,
            &mut updated_tracks,
            |a| ts.get(&a).copied(),
            |_| 500_000_000.,
            500_000_000.,
        );
        assert!(ready && detected);
        assert_eq!(trigger, 0x53F);
        assert_eq!(required, 64);
    }

    fn attempt_start(_trigger: &mut u32) -> u32 {
        0x500
    }

    #[test]
    fn a_split_scan_does_not_publish_the_upper_half_twice() {
        let mut mando = MandoScan::default();
        let mut trigger = 0x51F;
        let mut required = 32;
        let mut updated_tracks = IntegerSet::default();
        let lower_ts = full_scan(0, false)
            .into_iter()
            .filter(|(a, _)| *a <= 0x51F)
            .collect::<BTreeMap<_, _>>();
        // First batch: the lower bank only → published the old 32-slot way.
        let (ready, detected) = mando.tracks_ready(
            set(0x500..=0x51F),
            0,
            0x500,
            &mut trigger,
            &mut required,
            &mut updated_tracks,
            |a| lower_ts.get(&a).copied(),
            |_| 500_000_000.,
            500_000_000.,
        );
        assert!(ready && !detected);
        assert_eq!(trigger, 0x51F);
        // Second batch: the upper bank completes the 64-slot scan.
        let upper_ts = full_scan(0, true)
            .into_iter()
            .filter(|(a, _)| *a >= 0x520)
            .collect::<BTreeMap<_, _>>();
        let (ready, detected) = mando.tracks_ready(
            set(0x520..=0x53F),
            10_000_000,
            0x500,
            &mut trigger,
            &mut required,
            &mut updated_tracks,
            |a| upper_ts.get(&a).copied().or_else(|| lower_ts.get(&a).copied()),
            |_| 500_000_000.,
            500_000_000.,
        );
        assert!(!ready && detected);
        assert_eq!(trigger, 0x53F);
        assert_eq!(required, 64);
    }

    #[test]
    fn incomplete_or_wrong_bus_does_not_identify_the_upper_bank() {
        let mut mando = MandoScan::default();
        let mut trigger = 0x51F;
        let mut required = 32;
        let mut updated_tracks = IntegerSet::default();
        // Lower 32 + tail only: no intervening upper slots → not 64 slots.
        let mut ts = BTreeMap::new();
        for a in 0x500..0x520 {
            ts.insert(a, 0);
        }
        ts.insert(0x53F, 1_000_000);
        let mut fresh = set((0x500..0x520).collect::<Vec<_>>());
        fresh.insert(0x53F);
        let (ready, detected) = mando.tracks_ready(
            fresh,
            0,
            0x500,
            &mut trigger,
            &mut required,
            &mut updated_tracks,
            |a| ts.get(&a).copied(),
            |_| 500_000_000.,
            500_000_000.,
        );
        assert!(ready && !detected);
        assert_eq!(trigger, 0x51F);
        assert_eq!(required, 32);
    }

    #[test]
    fn a_missing_terminal_frame_times_out_after_half_a_period() {
        let mut mando = MandoScan::default();
        let mut trigger = 0x53F;
        let mut required = 64;
        let mut updated_tracks = IntegerSet::default();
        let ts = full_scan(0, false);
        // A scan whose lower tail and terminal frame are missing: wait at most
        // 25 ms, then publish only the measured slots.
        let mut partial = set(0x500..0x51F);
        for address in 0x520..=0x53E {
            partial.insert(address);
        }
        let (ready, _) = mando.tracks_ready(
            partial,
            0,
            0x500,
            &mut trigger,
            &mut required,
            &mut updated_tracks,
            |a| ts.get(&a).copied(),
            |_| 500_000_000.,
            500_000_000.,
        );
        assert!(!ready);
        let (ready, _) = mando.tracks_ready(
            set(Vec::<u32>::new()),
            25_000_000,
            0x500,
            &mut trigger,
            &mut required,
            &mut updated_tracks,
            |a| ts.get(&a).copied(),
            |_| 500_000_000.,
            500_000_000.,
        );
        assert!(ready);
        assert!(updated_tracks.contains(0x520));
        assert!(!updated_tracks.contains(0x53F));
    }
}
