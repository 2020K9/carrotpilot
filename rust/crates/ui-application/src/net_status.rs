//! External internet reachability for the NET indicator on the home and road screens.
//!
//! Wi-Fi or cell registration does not say whether the internet is actually reachable, so a
//! background thread opens a TCP connection to a public DNS server every 5 s with a 1 s
//! timeout. Drawing reads only an atomic flag, so the UI loop never waits for the probe.
use crate::paint::color;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

pub const PROBE_INTERVAL: Duration = Duration::from_secs(5);
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
pub const PROBES: [&str; 2] = ["1.1.1.1:53", "8.8.8.8:53"];
pub const ONLINE_COLOR: u32 = color(0, 220, 90, 255);
pub const OFFLINE_COLOR: u32 = color(255, 90, 70, 255);

static ONLINE: AtomicBool = AtomicBool::new(false);
static STARTED: OnceLock<()> = OnceLock::new();

/// Starts the background checker once. Safe to call from any thread.
pub fn start() {
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("net-status".into())
            .stack_size(128 * 1024)
            .spawn(|| loop {
                ONLINE.store(probe(), Ordering::Relaxed);
                std::thread::sleep(PROBE_INTERVAL);
            });
    });
}

/// Last probe result. Never blocks; starts the checker on first use.
pub fn online() -> bool {
    start();
    ONLINE.load(Ordering::Relaxed)
}

/// One reachability probe: a short TCP connect to the first answering public DNS server.
pub fn probe() -> bool {
    PROBES.iter().any(|probe| {
        probe
            .parse::<SocketAddr>()
            .ok()
            .is_some_and(|address| TcpStream::connect_timeout(&address, PROBE_TIMEOUT).is_ok())
    })
}

/// Short label for the on-road badge.
pub fn road_label(online: bool) -> &'static str {
    if online {
        "NET"
    } else {
        "NO NET"
    }
}

/// Label for the home screen, where there is room for the full state.
pub fn home_label(online: bool) -> &'static str {
    if online {
        "NET ONLINE"
    } else {
        "NET OFFLINE"
    }
}

pub fn tint(online: bool) -> u32 {
    if online {
        ONLINE_COLOR
    } else {
        OFFLINE_COLOR
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_colors_follow_the_probe_result() {
        assert_eq!(road_label(true), "NET");
        assert_eq!(road_label(false), "NO NET");
        assert_eq!(home_label(true), "NET ONLINE");
        assert_eq!(home_label(false), "NET OFFLINE");
        assert_eq!(tint(true), ONLINE_COLOR);
        assert_eq!(tint(false), OFFLINE_COLOR);
        assert_ne!(ONLINE_COLOR, OFFLINE_COLOR);
    }

    #[test]
    fn probes_are_valid_socket_addresses() {
        for probe in PROBES {
            assert!(probe.parse::<SocketAddr>().is_ok(), "{probe}");
        }
    }

    #[test]
    fn online_never_waits_for_the_network() {
        let start = std::time::Instant::now();
        let _ = online();
        assert!(start.elapsed() < Duration::from_millis(100));
        // A second read is a plain atomic load.
        let start = std::time::Instant::now();
        let _ = online();
        assert!(start.elapsed() < Duration::from_millis(10));
    }
}
