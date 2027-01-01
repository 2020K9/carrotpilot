//! Offline startup clock floor before model delivery; never move a current clock back.
use super::Paths;
use crate::Error;
use std::{
    ffi::OsString,
    fs,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Kept outside Git and the restorable Params store (`build_time.py`).
const LAST_SYNC: &str = "/data/carrot/state/last_synced_epoch";
/// A fresh network synchronization must never be overridden by an offline estimate.
const NETWORK_SYNC: &str = "/run/systemd/timesync/synchronized";

pub trait Platform {
    fn run(&mut self, argv: Vec<OsString>) -> Result<Vec<u8>, Error>;
    fn now(&mut self) -> Result<f64, Error>;
    fn message(&mut self, text: &str);
    fn network_synchronized(&mut self) -> bool {
        Path::new(NETWORK_SYNC).exists()
    }
    fn saved_epoch(&mut self) -> u64 {
        saved_epoch(Path::new(LAST_SYNC))
    }
}
fn saved_epoch(path: &Path) -> u64 {
    let Ok(raw) = fs::read(path) else {
        return 0;
    };
    if raw.len() != 10 || !raw.iter().all(u8::is_ascii_digit) {
        return 0;
    }
    let value = raw
        .iter()
        .fold(0u64, |acc, byte| acc * 10 + u64::from(byte - b'0'));
    if (1_704_067_200..2_051_222_400).contains(&value) {
        value
    } else {
        0
    }
}
fn utc(epoch: f64) -> Result<String, Error> {
    if !epoch.is_finite() || !(-62135596800.0..253402300800.0).contains(&epoch) {
        return Err(Error::Configuration(
            "clock timestamp is outside supported UTC range".into(),
        ));
    }
    let seconds = epoch.trunc() as i64;
    let fractional = (epoch.fract() * 1_000_000.0).round_ties_even() as i64;
    let micros = seconds * 1_000_000 + fractional;
    let time = chrono::DateTime::from_timestamp_micros(micros)
        .ok_or_else(|| Error::Configuration("invalid UTC timestamp".into()))?;
    Ok(if micros % 1_000_000 == 0 {
        time.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    } else {
        time.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
    })
}
pub fn ensure(repo: &Path, platform: &mut impl Platform) -> Result<(), Error> {
    let output = platform.run(vec![
        "git".into(),
        "-C".into(),
        repo.into(),
        "show".into(),
        "-s".into(),
        "--format=%ct".into(),
        "HEAD".into(),
    ])?;
    let stamp = std::str::from_utf8(&output)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| Error::Configuration("Invalid HEAD commit timestamp".into()))?;
    let commit = stamp as f64;
    let commit_utc = utc(commit)?;
    let now = platform.now()?;
    platform.message(&format!(
        "[build-time] device={} HEAD={commit_utc}",
        utc(now)?
    ));
    // An offline estimate must never override this boot's network synchronization.
    let saved = if platform.network_synchronized() {
        0.
    } else {
        platform.saved_epoch() as f64
    };
    let floor = commit.max(saved);
    if now >= floor {
        platform.message("[build-time] Clock already meets startup floor; unchanged.");
        return Ok(());
    }
    if platform.now()? >= floor || (floor > commit && platform.network_synchronized()) {
        platform.message("[build-time] Clock caught up; unchanged.");
        return Ok(());
    }
    let stamp_floor = floor.trunc() as i64;
    let target = stamp_floor
        .checked_add(1)
        .ok_or_else(|| Error::Configuration("startup floor timestamp overflow".into()))?;
    platform.message(&format!(
        "[build-time] Advancing clock to {} (offline startup floor).",
        utc(target as f64)?
    ));
    platform.run(vec![
        "sudo".into(),
        "-n".into(),
        "date".into(),
        "-u".into(),
        "-s".into(),
        format!("@{target}").into(),
    ])?;
    let after = platform.now()?;
    platform.message(&format!("[build-time] After correction: {}", utc(after)?));
    if after < floor && !platform.network_synchronized() {
        return Err(Error::Configuration(
            "System clock is still older than the startup floor after correction".into(),
        ));
    }
    Ok(())
}
struct Native<'a>(&'a Paths);
impl Platform for Native<'_> {
    fn run(&mut self, argv: Vec<OsString>) -> Result<Vec<u8>, Error> {
        let output = openpilot_process_supervision::CapturedCommand {
            launcher: self.0.binary("openpilot-process-child"),
            cwd: self.0.repository.clone(),
            argv,
        }
        .capture(Duration::from_secs(10), None)
        .map_err(|e| Error::Configuration(format!("[build-time] {e}")))?;
        if !output.status.success() {
            return Err(Error::Configuration(format!(
                "[build-time] command failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(output.stdout)
    }
    fn now(&mut self) -> Result<f64, Error> {
        Ok(match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(value) => value.as_secs_f64(),
            Err(error) => -error.duration().as_secs_f64(),
        })
    }
    fn message(&mut self, text: &str) {
        println!("{text}");
    }
}
pub(super) fn prepare(paths: &Paths) -> Result<(), Error> {
    if paths.system.join("AGNOS").is_file() {
        ensure(&paths.repository, &mut Native(paths))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    struct Mock {
        stamp: String,
        times: VecDeque<f64>,
        calls: Vec<Vec<OsString>>,
        messages: Vec<String>,
        fail_at: Option<usize>,
        network: bool,
        saved: u64,
    }
    impl Platform for Mock {
        fn run(&mut self, argv: Vec<OsString>) -> Result<Vec<u8>, Error> {
            self.calls.push(argv);
            if self.fail_at == Some(self.calls.len()) {
                return Err(Error::Configuration("owned command failed".into()));
            }
            Ok(self.stamp.as_bytes().to_vec())
        }
        fn now(&mut self) -> Result<f64, Error> {
            Ok(self.times.pop_front().expect("unexpected clock read"))
        }
        fn message(&mut self, text: &str) {
            self.messages.push(text.into());
        }
        fn network_synchronized(&mut self) -> bool {
            self.network
        }
        fn saved_epoch(&mut self) -> u64 {
            self.saved
        }
    }
    fn mock(stamp: &str, times: &[f64]) -> Mock {
        Mock {
            stamp: stamp.into(),
            times: times.iter().copied().collect(),
            calls: Vec::new(),
            messages: Vec::new(),
            fail_at: None,
            network: false,
            saved: 0,
        }
    }
    #[test]
    fn original_floor_catchup_and_failure_scenarios() {
        const COMMIT: f64 = 1791158400.0;
        for now in [COMMIT, COMMIT + 1.0, COMMIT + 86400.0] {
            let mut p = mock("1791158400\n", &[now]);
            ensure(Path::new("checkout"), &mut p).unwrap();
            assert_eq!(p.calls.len(), 1);
            assert_eq!(
                p.calls[0],
                vec![
                    "git",
                    "-C",
                    "checkout",
                    "show",
                    "-s",
                    "--format=%ct",
                    "HEAD"
                ]
                .into_iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
            );
        }
        let mut p = mock(
            "1791158400",
            &[COMMIT - 86400.0, COMMIT - 86400.0, COMMIT + 1.0],
        );
        ensure(Path::new("checkout"), &mut p).unwrap();
        assert_eq!(
            p.calls[1],
            vec!["sudo", "-n", "date", "-u", "-s", "@1791158401"]
                .into_iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
        );
        assert!(p.messages.last().unwrap().contains("After correction:"));
        let mut p = mock("1791158400", &[COMMIT - 100.0, COMMIT + 100.0]);
        ensure(Path::new("checkout"), &mut p).unwrap();
        assert_eq!(p.calls.len(), 1);
        let mut p = mock("1791158400", &[COMMIT - 100.0; 3]);
        assert!(ensure(Path::new("checkout"), &mut p).is_err());
        assert_eq!(p.calls.len(), 2);
        for stamp in ["", "invalid", "-1", "0", "99999999999999999999999"] {
            let mut p = mock(stamp, &[]);
            assert!(ensure(Path::new("checkout"), &mut p).is_err());
            assert_eq!(p.calls.len(), 1);
        }
        for failure in [1, 2] {
            let mut p = mock("1791158400", &[COMMIT - 100.0; 2]);
            p.fail_at = Some(failure);
            assert!(ensure(Path::new("checkout"), &mut p).is_err());
            assert_eq!(p.calls.len(), failure);
        }
    }

    #[test]
    fn a_saved_epoch_raises_the_floor_unless_network_synced() {
        const COMMIT: f64 = 1791158400.0;
        let saved = 1_800_000_000u64;
        // Offline: the remembered epoch is above the commit floor.
        let mut p = mock("1791158400", &[COMMIT, COMMIT, 1_800_000_001.0]);
        p.saved = saved;
        ensure(Path::new("checkout"), &mut p).unwrap();
        assert_eq!(
            p.calls[1],
            vec!["sudo", "-n", "date", "-u", "-s", "@1800000001"]
                .into_iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
        );
        // With a network marker the saved estimate is ignored.
        let mut p = mock("1791158400", &[1_800_000_000.0]);
        p.saved = saved;
        p.network = true;
        ensure(Path::new("checkout"), &mut p).unwrap();
        assert_eq!(p.calls.len(), 1, "no clock advance");
        assert_eq!(p.saved_epoch(), saved);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("epoch");
        fs::write(&path, b"1800000000").unwrap();
        assert_eq!(saved_epoch(&path), saved);
        for bad in [
            b"bad".as_slice(),
            b"176000000",
            b"17600000000",
            b"1000000000",
        ] {
            fs::write(&path, bad).unwrap();
            assert_eq!(saved_epoch(&path), 0, "{bad:?}");
        }
    }
}
