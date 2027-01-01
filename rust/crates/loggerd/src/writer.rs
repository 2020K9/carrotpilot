use crate::diagnostics;
use crate::Error;
use openpilot_cereal::log_capnp::{event, sentinel::SentinelType};
use openpilot_logging::{log_site, record::Level};
use openpilot_params::Params;
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

/// zstd level 3: on a real 54 MB/min rlog it compresses 6.8x faster than the
/// original level 10 for a 7% larger file; compression was most of loggerd's CPU.
const LEVEL: i32 = 3;

struct Segment {
    path: PathBuf,
    rlog: zstd::stream::write::Encoder<'static, File>,
    qlog: zstd::stream::write::Encoder<'static, File>,
}

impl Segment {
    fn open(path: PathBuf) -> Result<Self, Error> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o775)
            .create(&path)?;
        File::create(path.join("rlog.lock"))?;
        Ok(Self {
            rlog: zstd::stream::write::Encoder::new(File::create(path.join("rlog.zst"))?, LEVEL)?,
            qlog: zstd::stream::write::Encoder::new(File::create(path.join("qlog.zst"))?, LEVEL)?,
            path,
        })
    }

    fn write(&mut self, bytes: &[u8], qlog: bool) -> Result<(), Error> {
        self.rlog.write_all(bytes)?;
        if qlog {
            self.qlog.write_all(bytes)?;
        }
        Ok(())
    }

    fn finish(self) -> Result<(), Error> {
        crate::files::close(self.rlog.finish()?)?;
        crate::files::close(self.qlog.finish()?)?;
        fs::remove_file(self.path.join("rlog.lock"))?;
        Ok(())
    }
}

pub struct Logger {
    root: PathBuf,
    pub route: String,
    pub part: i32,
    init: Vec<u8>,
    segment: Option<Segment>,
    preserved: Option<i32>,
}

impl Logger {
    pub fn new(root: &Path, route: String, init: Vec<u8>) -> Self {
        Self {
            root: root.to_owned(),
            route,
            init,
            part: -1,
            segment: None,
            preserved: None,
        }
    }

    pub fn path(&self) -> Result<&Path, Error> {
        self.segment
            .as_ref()
            .map(|segment| segment.path.as_path())
            .ok_or(Error::Invalid("segment is closed"))
    }

    pub fn next(&mut self, now: u64) -> Result<(), Error> {
        if self.segment.is_some() {
            self.sentinel(SentinelType::EndOfSegment, 0, now)?;
            if let Some(segment) = self.segment.take() {
                segment.finish()?;
            }
        }
        self.part = self
            .part
            .checked_add(1)
            .ok_or(Error::Invalid("segment overflow"))?;
        let mut segment = Segment::open(self.root.join(format!("{}--{}", self.route, self.part)))?;
        segment.write(&self.init, true)?;
        self.segment = Some(segment);
        self.sentinel(
            if self.part == 0 {
                SentinelType::StartOfRoute
            } else {
                SentinelType::StartOfSegment
            },
            0,
            now,
        )
    }

    pub fn write(&mut self, bytes: &[u8], qlog: bool) -> Result<(), Error> {
        self.segment
            .as_mut()
            .ok_or(Error::Invalid("segment is closed"))?
            .write(bytes, qlog)
    }

    fn sentinel(&mut self, kind: SentinelType, signal: i32, now: u64) -> Result<(), Error> {
        let mut message = capnp::message::Builder::new_default();
        let mut event = message.init_root::<event::Builder>();
        event.set_valid(true);
        event.set_log_mono_time(now);
        let mut sentinel = event.init_sentinel();
        sentinel.set_type(kind);
        sentinel.set_signal(signal);
        self.write(&capnp::serialize::write_message_to_words(&message), true)
    }

    pub fn close(&mut self, signal: i32, now: u64) -> Result<(), Error> {
        if self.segment.is_some() {
            self.sentinel(SentinelType::EndOfRoute, signal, now)?;
            if let Some(segment) = self.segment.take() {
                segment.finish()?;
            }
        }
        Ok(())
    }

    pub fn preserve(&mut self, params: &Params) -> Result<(), Error> {
        if self.preserved == Some(self.part) {
            return Ok(());
        }
        diagnostics::emit(
            log_site!(),
            Level::Warning,
            format!("preserving {}", self.path()?.display()),
        );
        if let Err(error) = rustix::fs::setxattr(
            self.path()?,
            "user.preserve",
            b"1",
            rustix::fs::XattrFlags::empty(),
        ) {
            diagnostics::emit(
                log_site!(),
                Level::Error,
                format!(
                    "setxattr user.preserve failed for {}: {}",
                    self.path()?.display(),
                    crate::diagnostics::errno_text(error.raw_os_error())
                ),
            );
        }
        let mut routes = params
            .get("AthenadRecentlyViewedRoutes")?
            .unwrap_or_default();
        routes.push(b',');
        routes.extend_from_slice(self.route.as_bytes());
        params.put("AthenadRecentlyViewedRoutes", &routes)?;
        self.preserved = Some(self.part);
        Ok(())
    }
}

pub fn route_name(params: &Params, root: &Path) -> Result<String, Error> {
    identifier_with_root(params, "RouteCount", Some(root))
}

pub fn identifier(params: &Params, key: &str) -> Result<String, Error> {
    identifier_with_root(params, key, None)
}

/// `next_route_count`: a settings restore or missing Params store can put the
/// next counter behind realdata, so scan the segment folder names once per
/// route (including routes missing segment zero).
pub fn next_route_count(root: &Path, mut count: u32) -> u32 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(entries) = fs::read_dir(root) else {
        return count;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let raw = name.as_bytes();
        if raw.len() < 23 || &raw[8..10] != b"--" || &raw[20..22] != b"--" {
            continue;
        }
        if !raw[10..20].iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        let Ok(route) = std::str::from_utf8(&raw[..8])
            .ok()
            .and_then(|text| u32::from_str_radix(text, 16).ok())
            .ok_or(())
        else {
            continue;
        };
        if std::str::from_utf8(&raw[22..]).is_err() || !raw[22..].iter().all(u8::is_ascii_digit) {
            continue;
        }
        if route < count {
            continue;
        }
        let is_directory = entry
            .path()
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir());
        if is_directory {
            count = if route == u32::MAX { route } else { route + 1 };
        }
    }
    count
}

pub fn identifier_with_root(
    params: &Params,
    key: &str,
    root: Option<&Path>,
) -> Result<String, Error> {
    let count = match params.get(key) {
        Ok(value) => value.unwrap_or_default(),
        Err(openpilot_params::Error::Io(_)) => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    let value = String::from_utf8_lossy(&count);
    let text = value.trim();
    let parse = |text: &str| -> Option<u32> {
        if let Some(rest) = text.strip_prefix('-') {
            rest.parse::<u32>().ok().map(u32::wrapping_neg)
        } else {
            text.parse::<u32>().ok()
        }
    };
    let mut counter = parse(text).unwrap_or(0);
    if key == "RouteCount" {
        if let Some(root) = root {
            let next = next_route_count(root, counter);
            if next != counter {
                diagnostics::emit(
                    log_site!(),
                    Level::Warning,
                    format!("Recovering RouteCount from {counter} to {next}"),
                );
            }
            counter = next;
        }
    }
    let stored = if counter == u32::MAX {
        counter
    } else {
        counter + 1
    };
    // logger_get_identifier ignores Params::put's I/O return code.
    let _ = params.put(key, stored.to_string().as_bytes());
    let mut random = [0_u8; 5];
    getrandom::fill(&mut random)?;
    let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("{counter:08x}--{suffix}"))
}

#[cfg(test)]
mod tests {
    use super::next_route_count;
    use std::fs;

    #[test]
    fn a_restored_route_counter_continues_after_the_highest_real_segment_folder() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "00000010--ABCDEF1234--0",
            "00000010--abcdef1234--12",
            "0000000a--0000000000--0",
        ] {
            fs::create_dir(root.path().join(name)).unwrap();
        }
        // A file, malformed name, or non-hex suffix is not a route folder.
        fs::write(root.path().join("00000099--0000000000--0"), b"x").unwrap();
        fs::create_dir(root.path().join("00000099--zzzzzzzzzz--0")).unwrap();
        fs::create_dir(root.path().join("00000099--0000000000--x")).unwrap();
        fs::create_dir(root.path().join("not-a-route")).unwrap();
        assert_eq!(next_route_count(root.path(), 0), 0x11);
        assert_eq!(next_route_count(root.path(), 0x10), 0x11);
        assert_eq!(next_route_count(root.path(), 0x11), 0x11);
        // Routes behind the stored count never move it; a missing root is safe.
        assert_eq!(next_route_count(root.path(), 0x20), 0x20);
        assert_eq!(next_route_count(&root.path().join("missing"), 5), 5);
    }
}
