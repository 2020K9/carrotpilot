use crate::{
    clock::{self, Clock, ClockSync},
    timezone::{self, Internet, Services},
    wire, Error,
};
use openpilot_logging::{
    log_site,
    record::{Level, Record},
};
use openpilot_messaging::{
    runtime::{PubMaster, SubMaster},
    state::Options,
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Default)]
pub struct State {
    pub last_timezone_attempt: u64,
}
impl State {
    /// Local timezone lookup, after the clocks publication as in `timed.py`.
    pub fn timezone(
        &mut self,
        gps: wire::Gps,
        usable: bool,
        host: &mut Host<'_>,
        stop: &AtomicBool,
    ) -> Result<(), Error> {
        let priority = timezone::priority(&timezone::current(&mut host.services)?);
        if priority < timezone::priority("wifi") {
            let interval = if priority == 0 {
                30_000_000_000
            } else {
                300_000_000_000
            };
            let now = host.clock.monotonic()?;
            if now.saturating_sub(self.last_timezone_attempt) > interval {
                self.last_timezone_attempt = host.clock.monotonic()?;
                let zone = host
                    .internet
                    .lookup_until_stopped(host.services.paths, stop);
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if let Some(zone) = zone {
                    timezone::apply(&zone, "wifi", &mut host.services)?;
                } else if usable {
                    timezone::apply(
                        &timezone::from_gps(gps.longitude)?,
                        "gps",
                        &mut host.services,
                    )?;
                }
            }
        }
        Ok(())
    }
}
pub struct Host<'a> {
    pub clock: &'a dyn Clock,
    pub services: Services<'a>,
    pub internet: &'a Internet,
}
pub fn run(host: &mut Host<'_>, cycles: Option<u64>, stop: &AtomicBool) -> Result<(), Error> {
    let service = if host.services.params.get_bool("UbloxAvailable")? {
        "gpsLocationExternal"
    } else {
        "gpsLocation"
    };
    let mut publisher = PubMaster::for_runtime(&["clocks"])?;
    let mut subscriber = SubMaster::for_runtime(&[service], Options::default())?;
    let mut state = State::default();
    let mut sync = ClockSync::default();
    let mut remaining = cycles;
    while !stop.load(Ordering::Relaxed) {
        subscriber.update(Duration::from_secs(1))?;
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let monotonic = host.clock.monotonic()?;
        let gps = wire::gps(&subscriber.state, service)?;
        let gps_usable = gps.usable(monotonic);
        let mut gps_epoch = gps_usable.then(|| gps.epoch());
        if let Some(epoch) = gps_epoch {
            let local = host.clock.local(epoch)?;
            let (minimum, maximum) = clock::bounds(host.clock, &host.services.paths.systemd)?;
            if !(minimum < local && local < maximum) {
                gps_epoch = None;
            }
        }
        if let Some(epoch) = gps_epoch {
            crate::set_time(epoch, host.clock, &mut host.services)?;
        }
        let wall = host.clock.wall_nanos()?;
        let marker = clock::network_marker(&host.services.paths.network_sync);
        let (confirmed, save) =
            sync.update(wall as f64 / 1e9, monotonic as f64 / 1e9, gps_epoch, marker);
        let valid = clock::valid(host.clock, &host.services.paths.systemd)? && confirmed;
        publisher.send("clocks", &wire::clocks(wall, monotonic, valid))?;
        if let Some(epoch) = save {
            if let Err(error) = clock::remember_epoch(&host.services.paths.last_sync, epoch) {
                host.services.logger.emit(
                    log_site!(),
                    Record::text(Level::Error, "timed.failed_saving_epoch".into())
                        .with_exception(error.to_string()),
                )?;
            }
        }
        state.timezone(gps, gps_usable, host, stop)?;
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if gps_epoch.is_some() {
            host.clock.sleep(Duration::from_secs(10), stop);
        }
        if let Some(count) = &mut remaining {
            *count -= 1;
            if *count == 0 {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_sync_needs_gps_or_a_fresh_network_marker_and_saves_every_five_minutes() {
        let mut sync = ClockSync::default();
        let (boot, wall) = (100.0, 1_760_000_000.0);
        // A plausible wall clock without a source is not confirmed.
        assert_eq!(sync.update(wall, boot, None, 0), (false, None));
        // A GPS epoch within 10 s confirms the offset and remembers the epoch.
        let (confirmed, save) = sync.update(wall, boot, Some(wall - 1.0), 3_000_000_000);
        assert!(confirmed);
        assert_eq!(save, Some(1_760_000_000));
        assert_eq!(sync.update(wall + 60.0, boot + 60.0, None, 0), (true, None));
        let (confirmed, save) = sync.update(wall + 301.0, boot + 301.0, None, 0);
        assert!(confirmed);
        assert_eq!(save, Some(1_760_000_301));
        // A step of 10 s or more drops the confirmation.
        let (confirmed, _) = sync.update(wall + 400.0, boot + 350.0, None, 0);
        assert!(!confirmed);
    }

    #[test]
    fn a_fresh_network_marker_confirms_the_offset_once() {
        let mut sync = ClockSync::default();
        let boot = 500.0;
        let wall = 1_760_000_000.0;
        // Marker written just now; a fresh mtime differs from the last one.
        let marker = 1_760_000_000 * 1_000_000_000u64;
        assert!(sync.update(wall, boot, None, marker).0);
        // The same marker does not confirm again after the offset is lost.
        assert!(!sync.update(wall + 20.0, boot, None, marker).0);
        // A new marker does.
        assert!(
            sync.update(wall + 30.0, boot, None, marker + 30_000_000_000)
                .0
        );
    }

    #[test]
    fn gps_usable_requires_valid_and_non_future_timestamps() {
        let now = 5_000_000_000;
        let gps = wire::Gps {
            updated: true,
            valid: true,
            log_mono_time: now - 1_000_000_000,
            has_fix: true,
            longitude: 0.0,
            unix_timestamp_millis: 0,
        };
        assert!(gps.usable(now));
        assert!(!wire::Gps {
            valid: false,
            ..gps
        }
        .usable(now));
        assert!(!gps.usable(now + 3_000_000_000));
        assert!(!gps.usable(now - 2_000_000_000));
    }
}
