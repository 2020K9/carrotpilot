//! Release abandoned loggerd markers once at device startup.
//!
//! Ported from ajouatom/openpilot `8a0dc87d1d` (`loggerd/boot_cleanup.py`):
//! before the recording and deletion workers start, remove the five known
//! logger lock files from route segments, once per boot (a `/dev/shm` marker
//! survives manager restarts but not a reboot). Unrelated files, symlinks and
//! attributes are left alone.

use std::fs::OpenOptions;
use std::path::Path;

const RECORDING_LOCKS: [&str; 5] = [
    "rlog.lock",
    "fcamera.hevc.lock",
    "ecamera.hevc.lock",
    "dcamera.hevc.lock",
    "qcamera.ts.lock",
];
const MARKER: &str = ".carrot_recording_locks_checked";

/// `[0-9a-f]{8}--[0-9a-f]{10}--[0-9]+` or
/// `[0-9]{4}-[0-9]{2}-[0-9]{2}--[0-9]{2}-[0-9]{2}-[0-9]{2}--[0-9]+`.
fn is_segment(name: &str) -> bool {
    let mut parts = name.split("--");
    let (Some(first), Some(second), Some(third), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let first_ok = (first.len() == 8 && first.bytes().all(|b| b.is_ascii_hexdigit()))
        || (first.len() == 10
            && first.as_bytes()[4] == b'-'
            && first.as_bytes()[7] == b'-'
            && first
                .bytes()
                .enumerate()
                .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit()));
    let second_ok = (second.len() == 10 && second.bytes().all(|b| b.is_ascii_hexdigit()))
        || (second.len() == 8
            && second.as_bytes()[2] == b'-'
            && second.as_bytes()[5] == b'-'
            && second
                .bytes()
                .enumerate()
                .all(|(i, b)| i == 2 || i == 5 || b.is_ascii_digit()));
    first_ok
        && second_ok
        && !third.is_empty()
        && third.bytes().all(|b| b.is_ascii_digit())
}

pub fn clear_recording_locks(root: &Path, shm: &Path) -> usize {
    // `/dev/shm` survives manager restarts, but not a device reboot. Never
    // infer whether a writer is active from the wall clock or the last route.
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(shm.join(MARKER))
    {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return 0,
        Err(error) => {
            eprintln!("Could not mark recording lock cleanup: {error}");
            return 0;
        }
    }
    let Ok(metadata) = std::fs::symlink_metadata(root) else {
        return 0;
    };
    if !metadata.is_dir() {
        return 0;
    }
    let Ok(segments) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut cleared = 0;
    for segment in segments.flatten() {
        let name = segment.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Ok(kind) = segment.file_type() else {
            continue;
        };
        if !is_segment(name) || !kind.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(segment.path()) else {
            continue;
        };
        for entry in files.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if RECORDING_LOCKS.contains(&file_name) && kind.is_file() {
                match std::fs::remove_file(entry.path()) {
                    Ok(()) => cleared += 1,
                    Err(error) => {
                        eprintln!(
                            "Could not clear recording lock in {name}: {error}"
                        );
                    }
                }
            }
        }
    }
    cleared
}

#[cfg(test)]
mod tests {
    use super::is_segment;

    #[test]
    fn clears_known_locks_once_per_boot_and_keeps_unrelated_files() {
        let base = std::env::temp_dir().join(format!("recording-locks-{}", std::process::id()));
        let root = base.join("realdata");
        let shm = base.join("shm");
        let segment = root.join("00000869--a1b2c3d4e5--0");
        std::fs::create_dir_all(&segment).unwrap();
        std::fs::create_dir_all(&shm).unwrap();
        std::fs::write(segment.join("rlog.lock"), b"").unwrap();
        std::fs::write(segment.join("fcamera.hevc.lock"), b"").unwrap();
        std::fs::write(segment.join("notes.txt"), b"keep").unwrap();
        assert_eq!(super::clear_recording_locks(&root, &shm), 2);
        assert!(!segment.join("rlog.lock").exists());
        assert!(segment.join("notes.txt").exists());
        // Same boot (marker present): no second pass.
        std::fs::write(segment.join("rlog.lock"), b"").unwrap();
        assert_eq!(super::clear_recording_locks(&root, &shm), 0);
        assert!(segment.join("rlog.lock").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn segment_names_follow_the_route_formats() {
        assert!(is_segment("00000869--a1b2c3d4e5--0"));
        assert!(is_segment("2026-12-29--07-20-31--12"));
        assert!(!is_segment("00000869--a1b2c3d4e5--x"));
        assert!(!is_segment("boot--a1b2c3d4e5--0"));
        assert!(!is_segment("00000869--a1b2c3d4e5"));
        assert!(!is_segment("00000869--a1b2c3d4e5--0--1"));
        assert!(!is_segment("2026-12-29--07-20--12"));
    }
}
