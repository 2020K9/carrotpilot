use super::{
    bus::Inputs,
    config::Config,
    parameters::{Write, Writes},
};
use crate::{owner::Owner, Error};
use openpilot_params::Params;
use std::{
    net::{Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket},
    sync::mpsc,
    time::{Duration, Instant},
};

pub fn local_ip(destination: Ipv4Addr) -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((destination, 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) => Some(ip),
        std::net::IpAddr::V6(_) => None,
    }
}
fn broadcast_ip(local: Option<Ipv4Addr>) -> Ipv4Addr {
    let Ok(interfaces) = nix::ifaddrs::getifaddrs() else {
        return Ipv4Addr::BROADCAST;
    };
    let mut interfaces: Vec<_> = interfaces
        .filter(|i| {
            i.address
                .as_ref()
                .and_then(|a| a.as_sockaddr_in())
                .is_some_and(|a| !a.ip().is_loopback())
        })
        .collect();
    interfaces.sort_by_key(|i| {
        i.address
            .as_ref()
            .and_then(|a| a.as_sockaddr_in())
            .map(|a| a.ip())
            != local
    });
    for interface in interfaces {
        if let Some(broadcast) = interface
            .broadcast
            .as_ref()
            .and_then(|a| a.as_sockaddr_in())
        {
            return broadcast.ip();
        }
        if let (Some(address), Some(mask)) = (
            interface.address.as_ref().and_then(|a| a.as_sockaddr_in()),
            interface.netmask.as_ref().and_then(|a| a.as_sockaddr_in()),
        ) {
            return Ipv4Addr::from(u32::from(address.ip()) | !u32::from(mask.ip()));
        }
    }
    Ipv4Addr::BROADCAST
}

/// SpeedSync: onroad the beacon goes out at 10 Hz regardless of peer
/// registration. The app's speed freshness window is 1.5 s, so a 1 Hz
/// beacon can exceed it with a single lost UDP packet. 1 Hz remains only
/// for the offroad discovery broadcast.
const BROADCAST_INTERVAL: f64 = 1.0;
const BROADCAST_REMOTE_INTERVAL: f64 = 0.2;
const BROADCAST_ONROAD_INTERVAL: f64 = 0.1;

fn broadcast_interval(is_onroad: bool, has_remote_peer: bool) -> f64 {
    if is_onroad {
        BROADCAST_ONROAD_INTERVAL
    } else if has_remote_peer {
        BROADCAST_REMOTE_INTERVAL
    } else {
        BROADCAST_INTERVAL
    }
}

/// SpeedSync gear spec: the app parsers recognise "R" (Naver) and
/// "R"/"reverse" (LucyWay), so send the one-letter form both accept.
fn normalize_gear(raw: &str) -> &'static str {
    match raw {
        "park" => "P",
        "reverse" => "R",
        "neutral" => "N",
        "drive" => "D",
        "sport" => "S",
        "low" => "L",
        "brake" => "B",
        "eco" => "E",
        "manumatic" => "M",
        _ => "",
    }
}

// HeadingSync: right turn is positive (bearing increase); the steering
// angle stays in the carState convention (left positive). The livePose
// yaw sign is a candidate the app verifies against the steering sign.
const HEADING_WHEELBASE_M: f64 = 3.105; // K9 wheelbase, measured
const HEADING_STEER_RATIO: f64 = 14.5; // K9 steering ratio

fn steering_model_heading_rate_deg_s(steering_angle_deg: f64, v_ego_ms: f64) -> Option<f64> {
    if !steering_angle_deg.is_finite() || !v_ego_ms.is_finite() {
        return None;
    }
    let road_wheel_rad = steering_angle_deg.to_radians() / HEADING_STEER_RATIO;
    // Left steering (+) decreases the bearing, hence the negation.
    Some(-(v_ego_ms * road_wheel_rad.tan() / HEADING_WHEELBASE_M).to_degrees())
}

fn round_to(value: f64, places: i32) -> f64 {
    let factor = 10f64.powi(places);
    (value * factor).round() / factor
}

/// A speed sample older than this is not worth sending: the app would take a
/// sample held by a dead link as a fresh one.
const NOTICE_MAX_AGE: Duration = Duration::from_millis(500);

/// One notice for the worker, which sets the payload's "ip".
struct Notice {
    payload: serde_json::Value,
    remote: Option<SocketAddr>,
    built: Instant,
}
struct Sent {
    local: Option<Ipv4Addr>,
    remote: bool,
    stale: bool,
    result: std::io::Result<()>,
}

pub struct Broadcast {
    work: mpsc::SyncSender<Notice>,
    results: mpsc::Receiver<Sent>,
    next: f64,
    last_error_log: f64,
    prev_onroad: bool,
    speed_sync_seq: u64,
    heading_cum_deg: f64,
    heading_prev_mono: Option<f64>,
}
impl Broadcast {
    pub fn new(config: &Config) -> Result<Self, Error> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.set_broadcast(true)?;
        let (bind, port) = (config.bind, config.broadcast_port);
        Self::start(move |notice| deliver(&socket, bind, port, notice))
    }
    /// The name lookup, the address list and send_to can each wait on a dead
    /// link without end, so they run apart from the tick that publishes
    /// carrotMan. The worker is never joined: a waiting one must not hold up
    /// the exit.
    fn start(mut deliver: impl FnMut(Notice) -> Sent + Send + 'static) -> Result<Self, Error> {
        let (work, notices) = mpsc::sync_channel(1);
        let (sent, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("carrot-notice".into())
            .spawn(move || {
                while let Ok(notice) = notices.recv() {
                    if sent.send(deliver(notice)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            work,
            results,
            next: 0.,
            last_error_log: 0.,
            prev_onroad: false,
            speed_sync_seq: 0,
            heading_cum_deg: 0.,
            heading_prev_mono: None,
        })
    }
    pub fn send(
        &mut self,
        owner: &mut Owner,
        inputs: &Inputs,
        params: &Params,
        writes: &Writes,
        config: &Config,
        now: f64,
    ) -> Result<(), Error> {
        while let Ok(sent) = self.results.try_recv() {
            self.collect(sent, owner, params, writes, now);
        }
        let onroad = params.get_bool("IsOnroad").unwrap_or(false);
        if onroad && !self.prev_onroad {
            // Coming onroad from the offroad 1 Hz wait: send the first
            // speed sample immediately.
            self.next = self.next.min(now);
        }
        self.prev_onroad = onroad;
        if now < self.next {
            return Ok(());
        }
        let remote = owner.peers.selected();
        self.next = now + broadcast_interval(onroad, remote.is_some());
        // Built on every due tick, so speed_seq and heading_cum_deg keep
        // advancing while the link holds the worker.
        match self.message(owner, inputs, params, config, onroad, now) {
            // Full: the link still holds an earlier notice, so this one is dropped.
            Ok(payload) => drop(self.work.try_send(Notice {
                payload,
                remote,
                built: Instant::now(),
            })),
            Err(error) => {
                super::diagnostics::queue_exception(params, writes, "tmux_send");
                eprintln!("carrot_man broadcast error: {error}");
            }
        }
        Ok(())
    }
    /// What the worker did with a notice, applied on the owner's thread.
    fn collect(
        &mut self,
        sent: Sent,
        owner: &mut Owner,
        params: &Params,
        writes: &Writes,
        now: f64,
    ) {
        if let Some(local) = sent.local {
            owner.ip_address = local.to_string();
            save_address(owner, writes);
        }
        if sent.stale {
            return;
        }
        match sent.result {
            Ok(()) => {
                if !sent.remote && !owner.route.navd_active {
                    owner.route.points.clear();
                    owner.route.active = false;
                }
            }
            Err(error) if matches!(error.raw_os_error(), Some(100 | 101 | 113)) => {
                owner
                    .peers
                    .clear_fallback(crate::ingress::peers::Fallback::Udp);
                owner.ip_address = "0.0.0.0".into();
                save_address(owner, writes);
                self.next = now + 5.;
                if now - self.last_error_log >= 30. {
                    eprintln!("carrot_man broadcast skipped: {error}");
                    self.last_error_log = now;
                }
            }
            Err(error) => {
                super::diagnostics::queue_exception(params, writes, "tmux_send");
                eprintln!("carrot_man broadcast error: {error}");
            }
        }
    }
}

/// An error on the tick costs a second of carrotMan, so a dead writer is only logged.
fn save_address(owner: &Owner, writes: &Writes) {
    if let Err(error) = writes.send(Write::Network(owner.ip_address.clone())) {
        eprintln!("carrot_man address not saved: {error}");
    }
}

fn deliver(socket: &UdpSocket, bind: Ipv4Addr, port: u16, mut notice: Notice) -> Sent {
    let local = if !bind.is_unspecified() {
        Some(bind)
    } else if std::path::Path::new("/TICI").is_file() {
        nix::unistd::gethostname().ok().and_then(|name| {
            name.to_str()
                .and_then(|name| (name, 0).to_socket_addrs().ok())
                .and_then(|mut addresses| {
                    addresses.find_map(|a| {
                        if let std::net::IpAddr::V4(ip) = a.ip() {
                            Some(ip)
                        } else {
                            None
                        }
                    })
                })
        })
    } else {
        local_ip(Ipv4Addr::new(8, 8, 8, 8))
    };
    let remote = notice.remote.is_some();
    // Checked after the lookup, which is one of the calls that can wait.
    if notice.built.elapsed() > NOTICE_MAX_AGE {
        return Sent {
            local,
            remote,
            stale: true,
            result: Ok(()),
        };
    }
    let result = local
        .ok_or_else(|| std::io::Error::from_raw_os_error(101))
        .and_then(|local| {
            let target = if let Some(remote) = notice.remote {
                remote.ip()
            } else if !bind.is_unspecified() {
                std::net::IpAddr::V4(bind)
            } else {
                std::net::IpAddr::V4(broadcast_ip(Some(local)))
            };
            notice.payload["ip"] = local.to_string().into();
            socket.send_to(
                notice.payload.to_string().as_bytes(),
                SocketAddr::new(target, port),
            )?;
            Ok(())
        });
    Sent {
        local,
        remote,
        stale: false,
        result,
    }
}

impl Broadcast {
    fn message(
        &mut self,
        owner: &Owner,
        inputs: &Inputs,
        params: &Params,
        config: &Config,
        onroad: bool,
        now: f64,
    ) -> Result<serde_json::Value, Error> {
        // SpeedSync: a speed sample is valid only while carState is alive
        // onroad. Invalid speed is omitted, not sent as 0: the app falls
        // back from car_speed_kph to v_ego_kph, so both must be absent or
        // a dead carState would read as a fresh stopped sample and freeze
        // virtual driving. With no sample the app's 1.5 s freshness
        // expires and it falls back to its own speed.
        let car = inputs.car.as_ref().filter(|_| onroad);
        let version = params
            .get("Version")?
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        let mut msg = serde_json::json!({"Carrot2":version,"IsOnroad":onroad,"CarrotRouteActive":owner.route.active,"ip":owner.ip_address,"port":config.udp_port,"navi_debug":0,"navi_http_port":config.http_port,
            "log_carrot":car.map_or("",|c|c.log_carrot.as_str()),"v_cruise_kph":car.map_or(0.,|c|c.v_cruise),"carcruiseSpeed":car.map_or(0.,|c|c.cruise_speed*3.6),"tbt_dist":owner.serv.nav.x_turn_distance,"sdi_dist":owner.serv.nav.speed_distance,
            "active":onroad&&inputs.selfdrive_active,"xState":if onroad{inputs.x_state}else{0},"trafficState":if onroad{inputs.traffic_state}else{0}});
        let obj = msg.as_object_mut().expect("json object literal");
        obj.insert(
            "car_speed_valid".into(),
            serde_json::Value::Bool(car.is_some()),
        );
        match car {
            Some(car) => {
                obj.insert(
                    "v_ego_kph".into(),
                    serde_json::json!((car.v_ego_cluster * 3.6 + 0.5).trunc()),
                );
                self.speed_sync_seq += 1;
                // Vehicle-original cluster speed, decimals kept.
                obj.insert(
                    "car_speed_kph".into(),
                    serde_json::json!(round_to(car.v_ego_cluster * 3.6, 2)),
                );
                obj.insert("car_speed_source".into(), serde_json::json!("can_cluster"));
                let gear = normalize_gear(&inputs.gear_raw);
                obj.insert("gear".into(), serde_json::json!(gear));
                if !inputs.gear_raw.is_empty() {
                    obj.insert("gear_raw".into(), serde_json::json!(inputs.gear_raw));
                }
                let reverse =
                    gear == "R" || inputs.gear_raw.contains("reverse") || car.v_ego < -0.1;
                obj.insert("reverse".into(), serde_json::Value::Bool(reverse));
                obj.insert("speed_seq".into(), serde_json::json!(self.speed_sync_seq));
                obj.insert(
                    "speed_t_mono_ms".into(),
                    serde_json::json!((now * 1000.0) as i64),
                );
                // HeadingSync: livePose yaw rate first, steering model as
                // fallback. The cumulative value covers UDP loss gaps.
                let (heading_rate, heading_source) = match inputs.live_pose_yaw_rate_deg_s {
                    Some(rate) => (Some(rate), "livePose_angularVelocityCalibrated"),
                    None => (
                        steering_model_heading_rate_deg_s(car.steering_angle_deg, car.v_ego),
                        "steering_model",
                    ),
                };
                match heading_rate {
                    Some(rate) => {
                        if let Some(prev_t) = self.heading_prev_mono {
                            let dt = now - prev_t;
                            if dt > 0.0 && dt <= 1.0 {
                                self.heading_cum_deg += rate * dt;
                            }
                        }
                        self.heading_prev_mono = Some(now);
                        obj.insert("heading_valid".into(), serde_json::Value::Bool(true));
                        obj.insert(
                            "heading_rate_deg_s".into(),
                            serde_json::json!(round_to(rate, 3)),
                        );
                        obj.insert(
                            "heading_cum_deg".into(),
                            serde_json::json!(round_to(self.heading_cum_deg, 3)),
                        );
                        obj.insert(
                            "heading_rate_source".into(),
                            serde_json::json!(heading_source),
                        );
                        obj.insert(
                            "steering_angle_deg".into(),
                            serde_json::json!(round_to(car.steering_angle_deg, 2)),
                        );
                        obj.insert(
                            "steering_rate_deg_s".into(),
                            serde_json::json!(round_to(inputs.steering_rate_deg, 2)),
                        );
                    }
                    None => {
                        // No zero rate: that would read as a straight sample.
                        obj.insert("heading_valid".into(), serde_json::Value::Bool(false));
                    }
                }
            }
            None => {
                let reason = if onroad {
                    "carState_not_alive"
                } else {
                    "offroad"
                };
                obj.insert("car_speed_invalid_reason".into(), serde_json::json!(reason));
            }
        }
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingress::peers::Fallback;

    #[test]
    fn interval_onroad_always_10hz() {
        assert_eq!(broadcast_interval(true, false), 0.1);
        assert_eq!(broadcast_interval(true, true), 0.1);
        assert_eq!(broadcast_interval(false, true), 0.2);
        assert_eq!(broadcast_interval(false, false), 1.0);
    }

    #[test]
    fn gear_letters() {
        assert_eq!(normalize_gear("park"), "P");
        assert_eq!(normalize_gear("reverse"), "R");
        assert_eq!(normalize_gear("neutral"), "N");
        assert_eq!(normalize_gear("drive"), "D");
        assert_eq!(normalize_gear("sport"), "S");
        assert_eq!(normalize_gear("low"), "L");
        assert_eq!(normalize_gear("brake"), "B");
        assert_eq!(normalize_gear("eco"), "E");
        assert_eq!(normalize_gear("manumatic"), "M");
        assert_eq!(normalize_gear("unknown"), "");
        assert_eq!(normalize_gear(""), "");
    }

    #[test]
    fn steering_model_sign_and_magnitude() {
        // Left steering 145 deg at 10 m/s: bearing decreases.
        let rate = steering_model_heading_rate_deg_s(145.0, 10.0).unwrap();
        assert!((rate - -32.54).abs() < 0.01, "{rate}");
        // Right steering: positive.
        assert!(steering_model_heading_rate_deg_s(-145.0, 10.0).unwrap() > 0.0);
        // Straight and stopped: zero.
        assert_eq!(steering_model_heading_rate_deg_s(0.0, 10.0), Some(0.0));
        assert_eq!(steering_model_heading_rate_deg_s(145.0, 0.0), Some(0.0));
        // Non-finite input: invalid, not zero.
        assert_eq!(steering_model_heading_rate_deg_s(f64::NAN, 10.0), None);
        assert_eq!(steering_model_heading_rate_deg_s(10.0, f64::INFINITY), None);
    }

    #[test]
    fn rounding() {
        assert_eq!(round_to(36.666, 2), 36.67);
        assert_eq!(round_to(-32.5436, 3), -32.544);
    }

    struct Bench {
        owner: Owner,
        inputs: Inputs,
        params: Params,
        writes: Writes,
        config: Config,
        _root: tempfile::TempDir,
    }
    impl Bench {
        fn new(broadcast_port: u16) -> Self {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().to_owned();
            let config = Config {
                params_root: Some(path.join("params")),
                memory_root: path.join("memory"),
                prefix: "d".into(),
                bind: Ipv4Addr::LOCALHOST,
                udp_port: 7706,
                tcp_port: 0,
                http_port: 7713,
                route_port: 0,
                kisa_port: 0,
                command_port: 0,
                broadcast_port,
                geos_library: None,
                data_root: path.clone(),
                repo_root: path.clone(),
                web_settings: path,
            };
            let settings = serde_json::from_value(serde_json::json!({"bump_speed":0.,"bump_time":0.,"bump_end_distance":0.,"control_end":0.,"rear_hold_distance":0.,"control_mode":0,"vehicle_can_control":0,"school_control":false,"camera_control_mode":0,"safety_factor":0.,"deceleration":0.,"countdown_mode":0,"turn_speed_mode":0,"map_turn_factor":0.,"auto_turn_speed":0.,"auto_turn_map_change":0,"auto_turn_control":0,"auto_turn_end":0.,"curve_lower_limit":0.,"is_metric":true,"road_limit_offset":0.,"curve_factor":0.,"language":"en"})).unwrap();
            Self {
                owner: Owner::new(settings),
                inputs: Inputs {
                    car: None,
                    selfdrive_alive: false,
                    distance_traveled: 0.,
                    selfdrive_active: false,
                    model: Default::default(),
                    model_usable: false,
                    model_stamp: 0,
                    gps: Default::default(),
                    v2: None,
                    v2_alive: false,
                    navd_route: None,
                    instruction: None,
                    x_state: 0,
                    traffic_state: 0,
                    network_connected: false,
                    lane_change_wait: 0,
                    gear_raw: String::new(),
                    steering_rate_deg: 0.,
                    live_pose_yaw_rate_deg_s: None,
                },
                params: super::super::parameters::open(&config).unwrap(),
                writes: Writes::new(&config).unwrap(),
                config,
                _root: root,
            }
        }
        fn send(&mut self, broadcast: &mut Broadcast, now: f64) {
            broadcast
                .send(
                    &mut self.owner,
                    &self.inputs,
                    &self.params,
                    &self.writes,
                    &self.config,
                    now,
                )
                .unwrap();
        }
    }

    /// Drive 6c: a send_to that never returned held carrotMan for 201 s.
    #[test]
    fn a_notice_that_waits_on_the_link_does_not_hold_the_tick() {
        let (release, held) = mpsc::channel::<()>();
        let (done, ticked) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bench = Bench::new(0);
            let mut broadcast = Broadcast::start(move |notice| {
                let _ = held.recv();
                Sent {
                    local: Some(Ipv4Addr::new(10, 0, 0, 7)),
                    remote: notice.remote.is_some(),
                    stale: false,
                    result: Ok(()),
                }
            })
            .unwrap();
            for tick in 0..4025 {
                bench.send(&mut broadcast, 1. + f64::from(tick) * 0.05);
            }
            done.send((bench, broadcast)).unwrap();
        });
        let (mut bench, mut broadcast) = ticked
            .recv_timeout(Duration::from_secs(20))
            .expect("the tick waits for the link");
        assert_eq!(bench.owner.ip_address, "0.0.0.0");
        // The link is back: the held notice's result reaches the owner.
        drop(release);
        for _ in 0..200 {
            bench.send(&mut broadcast, 300.);
            if bench.owner.ip_address == "10.0.0.7" {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no result after the link came back");
    }

    #[test]
    fn notices_keep_their_content_period_and_answer_to_a_dead_network() {
        let phone = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        phone
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut bench = Bench::new(phone.local_addr().unwrap().port());
        let mut broadcast = Broadcast::new(&bench.config).unwrap();
        let receive = || {
            let mut bytes = [0; 4096];
            let length = phone.recv(&mut bytes).unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes[..length]).unwrap()
        };
        bench.send(&mut broadcast, 10.);
        let notice = receive();
        assert_eq!(notice["ip"], "127.0.0.1");
        assert_eq!(notice["port"], 7706);
        assert_eq!(notice["navi_http_port"], 7713);
        assert_eq!(notice.as_object().unwrap().len(), 17);
        assert_eq!(broadcast.next, 11.);
        // An app is connected: five a second.
        let peer = SocketAddr::from((Ipv4Addr::LOCALHOST, 9));
        bench.owner.peers.set_fallback(Fallback::Udp, peer);
        bench.send(&mut broadcast, 11.);
        receive();
        assert_eq!(broadcast.next, 11.2);
        // No network: the app is forgotten and the next notice waits 5 s.
        let failed = Sent {
            local: None,
            remote: true,
            stale: false,
            result: Err(std::io::Error::from_raw_os_error(101)),
        };
        broadcast.collect(failed, &mut bench.owner, &bench.params, &bench.writes, 11.1);
        assert_eq!(bench.owner.peers.selected(), None);
        assert_eq!(bench.owner.ip_address, "0.0.0.0");
        assert_eq!(broadcast.next, 16.1);
    }

    /// K9 beacon: the onroad keys survive the move to the worker, and a sample
    /// that waited on the link is not sent once the link returns.
    #[test]
    fn k9_speed_and_heading_sync_through_the_worker() {
        let phone = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut bench = Bench::new(phone.local_addr().unwrap().port());
        bench.params.put_bool("IsOnroad", true).unwrap();
        bench.inputs.car = Some(crate::serv::types::CarState {
            v_ego: 10.,
            v_ego_cluster: 10.,
            steering_angle_deg: -29.,
            ..Default::default()
        });
        bench.inputs.gear_raw = "drive".into();
        let mut broadcast = Broadcast::new(&bench.config).unwrap();
        let receive = || {
            let mut bytes = [0; 4096];
            let length = phone.recv(&mut bytes).unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes[..length]).unwrap()
        };
        bench.send(&mut broadcast, 10.);
        let first = receive();
        bench.send(&mut broadcast, 10.1);
        let second = receive();
        assert!((broadcast.next - 10.2).abs() < 1e-9);
        for key in [
            "car_speed_valid", "car_speed_kph", "car_speed_source", "v_ego_kph", "gear",
            "gear_raw", "reverse", "speed_seq", "speed_t_mono_ms", "heading_valid",
            "heading_rate_deg_s", "heading_cum_deg", "heading_rate_source",
            "steering_angle_deg", "steering_rate_deg_s", "ip",
        ] {
            assert!(second.get(key).is_some(), "{key}");
        }
        assert_eq!(second["gear"], "D");
        assert_eq!(second["car_speed_kph"], 36.0);
        assert_eq!(first["speed_seq"], 1);
        assert_eq!(second["speed_seq"], 2);
        assert!(second["heading_cum_deg"].as_f64().unwrap() > 0.);
    }

    #[test]
    fn a_held_sample_is_dropped_and_heading_keeps_integrating() {
        let phone = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        phone.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let mut bench = Bench::new(phone.local_addr().unwrap().port());
        bench.params.put_bool("IsOnroad", true).unwrap();
        bench.inputs.car = Some(crate::serv::types::CarState {
            v_ego: 10.,
            v_ego_cluster: 10.,
            ..Default::default()
        });
        bench.inputs.live_pose_yaw_rate_deg_s = Some(10.);
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = bench.config.broadcast_port;
        let (release, held) = mpsc::channel::<()>();
        let mut broadcast = Broadcast::start(move |notice| {
            let _ = held.recv();
            deliver(&socket, Ipv4Addr::LOCALHOST, port, notice)
        })
        .unwrap();
        for tick in 0..=100 {
            bench.send(&mut broadcast, 10. + f64::from(tick) * 0.125);
        }
        assert_eq!(broadcast.speed_sync_seq, 101);
        assert!((broadcast.heading_cum_deg - 125.).abs() < 1e-6);
        std::thread::sleep(NOTICE_MAX_AGE + Duration::from_millis(200));
        drop(release);
        assert!(phone.recv(&mut [0; 4096]).is_err(), "a stale sample was sent");
    }
}
