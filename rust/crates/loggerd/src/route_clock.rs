//! `route_clock.h`: records each segment's recording start and end as the
//! optional directory xattr `user.carrot.clock` ("<start> <end>" epoch
//! seconds), so a late clock sync never rewrites files or mtimes. Only this
//! logger instance's monotonic times are comparable.
use std::path::{Path, PathBuf};

const BILLION: u64 = 1_000_000_000;

#[derive(Default)]
struct Segment {
    path: PathBuf,
    start: u64,
    end: u64,
}

#[derive(Default)]
pub struct RouteClock {
    start_ns: u64,
    last_sample_ns: u64,
    initial_offset: u64,
    offset_ns: u64,
    provisional: bool,
    pending: Vec<Segment>,
}

impl RouteClock {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Wall epoch nanoseconds at the moment the first segment opens.
    pub fn start(&mut self, mono: u64, wall: u64) {
        self.start_ns = mono;
        self.initial_offset = wall.saturating_sub(mono);
    }

    /// A `clocks` event: monotonic time, estimated wall time, and whether the
    /// wall time is valid.
    pub fn sample(&mut self, mono: u64, wall: u64, valid: bool) {
        if mono < self.start_ns || mono <= self.last_sample_ns {
            return;
        }
        self.last_sample_ns = mono;
        let wall_seconds = wall / BILLION;
        if !valid || wall <= mono || wall_seconds < 1_704_067_200 || wall_seconds >= 2_051_222_400 {
            self.offset_ns = 0;
            self.provisional = true;
            return;
        }
        // A later GPS or network fix can step the clock again mid-route.
        let reference = if self.offset_ns != 0 {
            self.offset_ns
        } else {
            self.initial_offset
        };
        self.offset_ns = wall - mono;
        let delta = self.offset_ns.abs_diff(reference);
        self.provisional = self.provisional || !self.pending.is_empty() || delta >= 10 * BILLION;
        let pending = std::mem::take(&mut self.pending);
        for segment in pending {
            self.save(&segment);
        }
    }

    /// Called when a segment closes: saves its bounds once the clock offset is
    /// known (now if provisional, later when a valid sample arrives).
    pub fn close_segment(&mut self, path: &Path, end: u64) {
        if end > self.start_ns {
            let segment = Segment {
                path: path.to_owned(),
                start: self.start_ns,
                end,
            };
            if self.offset_ns == 0 {
                self.pending.push(segment);
            } else if self.provisional {
                self.save(&segment);
            }
        }
        self.provisional = false;
        self.start_ns = end;
    }

    fn save(&self, segment: &Segment) {
        let start = (segment.start.saturating_add(self.offset_ns)) / BILLION;
        let end = (segment.end.saturating_add(self.offset_ns)) / BILLION;
        let value = format!("{start} {}", if end > start { end } else { start + 1 });
        // Optional directory metadata. An unsupported filesystem, a deleted
        // segment or a missing attribute leaves the existing mtime fallback.
        let _ = rustix::fs::lsetxattr(
            &segment.path,
            "user.carrot.clock",
            value.as_bytes(),
            rustix::fs::XattrFlags::empty(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock_text(path: &Path) -> Option<String> {
        let mut buf = [0u8; 32];
        let len = rustix::fs::getxattr(path, "user.carrot.clock", &mut buf[..]).ok()?;
        String::from_utf8(buf[..len].to_vec()).ok()
    }

    #[test]
    fn a_clock_correction_saves_start_and_end_without_touching_files() {
        let root = tempfile::tempdir().unwrap();
        let segment = root.path().join("route--0");
        std::fs::create_dir(&segment).unwrap();
        let mut clock = RouteClock::new();
        clock.start(1 * BILLION, 1_760_000_000 * BILLION);
        // The clock was stepped by 29 s from the boot estimate: provisional.
        clock.sample(2 * BILLION, 1_760_000_030 * BILLION, true);
        clock.close_segment(&segment, 3 * BILLION);
        assert_eq!(
            clock_text(&segment).as_deref(),
            Some("1760000029 1760000031")
        );
    }

    #[test]
    fn an_unchanged_clock_needs_no_correction_attribute() {
        let root = tempfile::tempdir().unwrap();
        let segment = root.path().join("route--0");
        std::fs::create_dir(&segment).unwrap();
        let mut clock = RouteClock::new();
        clock.start(1 * BILLION, 1_760_000_000 * BILLION);
        clock.sample(2 * BILLION, 1_760_000_001 * BILLION, true);
        clock.close_segment(&segment, 3 * BILLION);
        assert!(clock_text(&segment).is_none());
    }

    #[test]
    fn a_segment_closed_before_a_sample_is_saved_when_the_clock_arrives() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("route--0");
        let second = root.path().join("route--1");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let mut clock = RouteClock::new();
        clock.start(1 * BILLION, 1_760_000_000 * BILLION);
        // No clocks event yet: the segment is held pending.
        clock.close_segment(&first, 3 * BILLION);
        assert!(clock_text(&first).is_none());
        clock.sample(4 * BILLION, 1_760_000_010 * BILLION, true);
        assert!(clock_text(&first).is_some(), "pending segment saved");
        clock.close_segment(&second, 6 * BILLION);
        assert!(clock_text(&second).is_some(), "current offset used");
    }

    #[test]
    fn invalid_or_far_clock_samples_do_not_confirm_the_offset() {
        let root = tempfile::tempdir().unwrap();
        let segment = root.path().join("route--0");
        std::fs::create_dir(&segment).unwrap();
        let mut clock = RouteClock::new();
        clock.start(1 * BILLION, 1_760_000_000 * BILLION);
        clock.sample(2 * BILLION, 100, false);
        assert_eq!(clock.offset_ns, 0);
        clock.close_segment(&segment, 3 * BILLION);
        assert!(clock_text(&segment).is_none());
    }
}
