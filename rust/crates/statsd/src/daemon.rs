use crate::{
    aggregation::{Flush, Metrics, Tags},
    Error, FILE_LIMIT, FLUSH_SECONDS, STATS_SOCKET,
};
use openpilot_logging::{
    log_site,
    producer::Logger,
    record::{Level, Record},
    Value,
};
use openpilot_messaging::{runtime::SubMaster, state::Options};
use std::{
    fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub use crate::clock::{Clock, SystemClock};
pub struct Configuration {
    pub endpoint: String,
    pub directory: PathBuf,
    pub source_root: PathBuf,
    pub device_type: Option<String>,
}
impl Configuration {
    pub fn for_runtime() -> Result<Self, Error> {
        let tici = Path::new("/TICI").is_file();
        let directory = if tici {
            PathBuf::from("/data/stats/")
        } else {
            let mut home = std::env::var_os("HOME")
                .or_else(|| home::home_dir().map(PathBuf::into_os_string))
                .ok_or(Error::Configuration("home directory unavailable"))?;
            home.push("/.comma");
            home.push(std::env::var_os("OPENPILOT_PREFIX").unwrap_or_default());
            home.push("/stats");
            PathBuf::from(home)
        };
        Ok(Self {
            endpoint: STATS_SOCKET.into(),
            directory,
            source_root: std::env::current_dir()?,
            device_type: None,
        })
    }
}
pub fn run(
    configuration: &Configuration,
    clock: &mut impl Clock,
    stop: &AtomicBool,
) -> Result<(), Error> {
    run_with_events(configuration, clock, stop, emit_event)
}
/// Run the same daemon with an injectable metric logging boundary. The fourth
/// input is independent of clocks/paths and preserves the source nested log-error handler.
pub fn run_with_events(
    configuration: &Configuration,
    clock: &mut impl Clock,
    stop: &AtomicBool,
    mut emit: impl FnMut(&mut Logger, &str, (&str, &str)) -> Result<(), Error>,
) -> Result<(), Error> {
    let factory = openpilot_logging::producer::Factory::for_runtime()?;
    let mut logger = factory.logger();
    let dongle_id = openpilot_params_typed::get_string(
        &openpilot_params::Params::for_runtime()?,
        "DongleId",
        &mut logger,
    )?;
    let context = zmq::Context::new();
    let socket = context.socket(zmq::PULL)?;
    socket.bind(&configuration.endpoint)?;
    fs::create_dir_all(&configuration.directory)?;
    let metadata = openpilot_runtime_version::get_build_metadata(&configuration.source_root)?;
    let tags = Tags::new(&metadata, || {
        Ok(match &configuration.device_type {
            Some(value) => value.clone(),
            None if Path::new("/TICI").is_file() => {
                fs::read_to_string("/sys/firmware/devicetree/base/model")?
                    .trim_matches('\0')
                    .rsplit("comma ")
                    .next()
                    .unwrap_or("")
                    .to_owned()
            }
            None => "pc".into(),
        })
    })?;
    let mut subscriber = SubMaster::for_runtime(&["deviceState"], Options::default())?;
    let mut storage = Storage::new(configuration.directory.clone());
    let mut last_flush = clock.monotonic()?;
    let mut metrics = Metrics::default();
    while !stop.load(Ordering::Relaxed) {
        let previous = started(&subscriber)?;
        subscriber.update(Duration::from_millis(100))?;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let packet = match socket.recv_bytes(zmq::DONTWAIT) {
                Ok(packet) => packet,
                Err(zmq::Error::EINTR) => continue,
                Err(zmq::Error::EAGAIN) => break,
                Err(error) => return Err(error.into()),
            };
            let metric = String::from_utf8(packet)?;
            crate::events::report(metrics.ingest(&metric), &metric, |name, field| {
                emit(&mut logger, name, field)
            })?;
        }
        let current = started(&subscriber)?;
        if clock.monotonic()? > last_flush + FLUSH_SECONDS || current != previous {
            let output = metrics.render(
                &tags,
                &Flush {
                    started: current,
                    timestamp_ns: clock.timestamp_ns()?,
                    dongle_id: dongle_id.clone(),
                },
            )?;
            last_flush = clock.monotonic()?;
            if storage.publish(&output)? == Publication::Full {
                logger.emit(
                    log_site!(),
                    Record::text(Level::Error, "stats dir full".into()),
                )?;
            }
        }
    }
    Ok(())
}
fn started(subscriber: &SubMaster) -> Result<bool, Error> {
    use openpilot_messaging::state::Error as StateError;
    match subscriber
        .state
        .topic("deviceState")?
        .event()?
        .which()
        .map_err(capnp::Error::from)?
    {
        openpilot_cereal::log_capnp::event::DeviceState(state) => Ok(state?.get_started()),
        _ => Err(StateError::Configuration("deviceState union expected").into()),
    }
}
pub fn emit_event(logger: &mut Logger, name: &str, field: (&str, &str)) -> Result<(), Error> {
    logger.emit(
        log_site!(),
        Record::event(
            name,
            vec![],
            [(field.0.into(), Value::Text(field.1.into()))]
                .into_iter()
                .collect(),
        )?,
    )?;
    Ok(())
}
#[derive(Debug, PartialEq, Eq)]
pub enum Publication {
    Empty,
    Full,
    Written(PathBuf),
}
pub struct Storage {
    directory: PathBuf,
    boot_uid: String,
    index: u64,
}
impl Storage {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            boot_uid: uuid::Uuid::new_v4().to_string()[..8].into(),
            index: 0,
        }
    }
    pub fn publish(&mut self, output: &[u32]) -> Result<Publication, Error> {
        self.publish_with(output, comma_connect_enabled())
    }
    fn publish_with(&mut self, output: &[u32], connect: bool) -> Result<Publication, Error> {
        if output.is_empty() {
            return Ok(Publication::Empty);
        }
        if !make_stats_space(&self.directory, connect)? {
            return Ok(Publication::Full);
        }
        let destination = self
            .directory
            .join(format!("{}_{}", self.boot_uid, self.index));
        if destination.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "stats file exists",
            )
            .into());
        }
        // NamedTemporaryFile(delete=False): even encoding/write/rename failures leave the
        // temporary file. No fsync is introduced into the source publication contract.
        let temporary = tempfile::Builder::new()
            .prefix("tmp")
            .tempfile_in(&self.directory)?;
        let (mut file, path) = temporary.keep().map_err(|error| error.error)?;
        let text: String = output
            .iter()
            .copied()
            .map(char::from_u32)
            .collect::<Option<_>>()
            .ok_or(Error::Unicode)?;
        file.write_all(text.as_bytes())?;
        drop(file);
        fs::rename(path, &destination)?;
        self.index += 1;
        Ok(Publication::Written(destination))
    }
}

fn comma_connect_enabled() -> bool {
    std::env::var("COMMA_CONNECT_ENABLED").is_ok_and(|value| value == "1")
}

/// Only completed `<boot_uid>_<index>` files (8 lowercase hex, underscore, digits).
fn stats_file_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 10
        && bytes[..8]
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && bytes[8] == b'_'
        && bytes[9..].iter().all(u8::is_ascii_digit)
}

/// `statsd.py _make_stats_space`: reclaim 1% of the oldest completed files at a
/// time instead of scanning everything on every flush. With Connect enabled
/// Athena owns the queue; a symlinked directory is left alone.
fn make_stats_space_with_limit(
    directory: &Path,
    connect: bool,
    limit: usize,
) -> Result<bool, Error> {
    let entries = fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
    if entries.len() < limit {
        return Ok(true);
    }
    if connect
        || fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return Ok(false);
    }
    let mut candidates: Vec<(i128, PathBuf)> = Vec::new();
    for entry in entries {
        let name = entry.file_name();
        if !stats_file_name(&name.to_string_lossy()) {
            continue;
        }
        let path = entry.path();
        let Ok(info) = fs::symlink_metadata(&path) else {
            continue;
        };
        if info.file_type().is_file() && info.nlink() == 1 {
            let modified = i128::from(info.mtime()) * 1_000_000_000 + i128::from(info.mtime_nsec());
            candidates.push((modified, path));
        }
    }
    candidates.sort_by(|first, second| first.0.cmp(&second.0).then_with(|| first.1.cmp(&second.1)));
    let batch = (limit / 100).max(1);
    let mut removed = 0usize;
    for (_, path) in candidates {
        if removed >= batch {
            break;
        }
        if fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    Ok(fs::read_dir(directory)?.count() < limit)
}

fn make_stats_space(directory: &Path, connect: bool) -> Result<bool, Error> {
    make_stats_space_with_limit(directory, connect, FILE_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_stats_dir_rotates_its_oldest_file_and_leaves_others_alone() {
        let root = tempfile::tempdir().unwrap();
        let limit = 10;
        for index in 0..10 {
            let path = root.path().join(format!("aaaaaaaa_{index}"));
            fs::write(&path, b"x").unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        fs::write(root.path().join("tmpkeep"), b"x").unwrap();
        fs::write(root.path().join("not-a-stats-file"), b"x").unwrap();
        assert!(!make_stats_space_with_limit(root.path(), true, limit).unwrap());
        assert!(root.path().join("aaaaaaaa_0").exists());
        // The batch removes one complete file; unlike the old storage, the
        // next publish could still write when space was made below the limit.
        assert!(!make_stats_space_with_limit(root.path(), false, limit).unwrap());
        assert!(!root.path().join("aaaaaaaa_0").exists());
        assert!(root.path().join("aaaaaaaa_1").exists());
        assert!(root.path().join("tmpkeep").exists());
        assert!(root.path().join("not-a-stats-file").exists());
    }

    #[test]
    fn a_symlinked_stats_dir_is_not_rotated() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        fs::create_dir(&real).unwrap();
        for index in 0..10 {
            fs::write(real.join(format!("aaaaaaaa_{index}")), b"x").unwrap();
        }
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(!make_stats_space_with_limit(&link, false, 10).unwrap());
        assert_eq!(fs::read_dir(&real).unwrap().count(), 10);
    }

    #[test]
    fn publish_writes_the_boot_uid_file_and_ignores_empty_output() {
        let root = tempfile::tempdir().unwrap();
        let mut storage = Storage::new(root.path().to_path_buf());
        assert_eq!(
            storage.publish_with(&[], false).unwrap(),
            Publication::Empty
        );
        let written = storage.publish_with(&[65, 66], false).unwrap();
        let Publication::Written(path) = written else {
            panic!("expected written stats file");
        };
        assert_eq!(fs::read_to_string(path).unwrap(), "AB");
        assert!(root.path().join(format!("{}_0", storage.boot_uid)).exists());
    }
}
