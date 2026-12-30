use super::{
    bus::Inputs,
    config::Config,
    parameters::{Write, Writes},
};
use crate::{owner::Owner, Error};
use openpilot_params::Params;
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};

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

pub struct Broadcast {
    socket: UdpSocket,
    next: f64,
    last_error_log: f64,
    prev_onroad: bool,
    speed_sync_seq: u64,
    heading_cum_deg: f64,
    heading_prev_mono: Option<f64>,
}
impl Broadcast {
    pub fn new() -> Result<Self, Error> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.set_broadcast(true)?;
        Ok(Self {
            socket,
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
        let local = if !config.bind.is_unspecified() {
            Some(config.bind)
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
        let result = (|| {
            let local = local.ok_or_else(|| std::io::Error::from_raw_os_error(101))?;
            owner.ip_address = local.to_string();
            writes.send(Write::Network(owner.ip_address.clone()))?;
            let target = if let Some(remote) = remote {
                remote.ip()
            } else if !config.bind.is_unspecified() {
                std::net::IpAddr::V4(config.bind)
            } else {
                std::net::IpAddr::V4(broadcast_ip(Some(local)))
            };
            let payload = self.message(owner, inputs, params, config, onroad, now)?;
            self.socket.send_to(
                payload.as_bytes(),
                SocketAddr::new(target, config.broadcast_port),
            )?;
            if remote.is_none() && !owner.route.navd_active {
                owner.route.points.clear();
                owner.route.active = false;
            }
            Ok::<_, Error>(())
        })();
        if let Err(Error::Io(error)) = &result {
            if matches!(error.raw_os_error(), Some(100 | 101 | 113)) {
                owner
                    .peers
                    .clear_fallback(crate::ingress::peers::Fallback::Udp);
                owner.ip_address = "0.0.0.0".into();
                writes.send(Write::Network(owner.ip_address.clone()))?;
                self.next = now + 5.;
                if now - self.last_error_log >= 30. {
                    eprintln!("carrot_man broadcast skipped: {error}");
                    self.last_error_log = now;
                }
                return Ok(());
            }
        }
        if let Err(error) = result {
            super::diagnostics::queue_exception(params, writes, "tmux_send");
            eprintln!("carrot_man broadcast error: {error}");
        }
        Ok(())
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
    ) -> Result<String, Error> {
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
        Ok(msg.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
