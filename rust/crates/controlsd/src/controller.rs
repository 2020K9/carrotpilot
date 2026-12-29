use crate::{
    applied::{flags as F, Gate, Off, Tuning as AppliedTuning},
    centering::{Centering, Sample},
    centering_strength::{Observation, Strength},
    config::Config,
    inputs::{Inputs, Pose},
    interface::ControlInterface,
    lateral::{Lateral, Log},
    longitudinal::Longitudinal,
    parameters::Parameters,
    suspend::Suspend,
    Error,
};
use openpilot_control_policy::{
    drive::{self, Plan},
    math::{interp, maximum, smooth},
    pid::{Gain, Gains, Multiplicative, Pid, Step},
    vehicle::VehicleModel,
};

/// The laneless smoothing of the model's curvature in controlsd (carrot c4-v1).
/// lagd measures the lateral delay from the curvature before this filter
/// (`desiredCurvatureTarget`), so `liveDelay` includes it; places that need
/// the actuator alone subtract it. Same value as
/// `openpilot_torqued::CONTROLS_LATERAL_SMOOTH_S`.
pub const LANELESS_SMOOTH_S: f64 = 0.1;

/// Always-on steering minimum speed (`AlwaysLateralMinSpeed`, km/h).
/// Upstream kovapilot `kova_minspeed_1227`/`kova_minspeed2_1227`: with cruise
/// off below the setting, always-on steering pauses quietly like the gear
/// pause and resumes from the setting + 3 km/h; when cruise ends below the
/// setting, steering carries on until the car stops or reaches it.
#[derive(Default)]
pub struct AlwaysMinSpeed {
    /// Paused below the limit; latched until the setting + 3 km/h.
    pub low: bool,
    /// Cruise ended below the limit: no speed pause until stopped or fast again.
    pub carry: bool,
}

impl AlwaysMinSpeed {
    /// Seconds of hysteresis: resume once this far above the setting (km/h).
    pub const RESUME_KPH: f64 = 3.;

    /// Whether always-on steering pauses for this speed.
    pub fn pause(
        &mut self,
        speed: f64,
        standstill: bool,
        limit: f64,
        cruise: bool,
        always: bool,
        was_enabled: bool,
    ) -> bool {
        if limit <= 0. || cruise || !always {
            self.low = false;
            self.carry = false;
            return false;
        }
        let kph = speed * 3.6;
        if was_enabled && kph < limit {
            self.carry = true;
        }
        if self.carry {
            if standstill || kph >= limit + Self::RESUME_KPH {
                self.carry = false;
            } else {
                self.low = false;
                return false;
            }
        }
        let threshold = if self.low {
            limit + Self::RESUME_KPH
        } else {
            limit
        };
        self.low = kph < threshold;
        self.low
    }
}

pub struct Command {
    pub enabled: bool,
    pub lateral: bool,
    pub longitudinal: bool,
    pub left: bool,
    pub right: bool,
    /// Parallax's request is in this command.
    pub parallax: bool,
    /// Parallax steering is actually steering this frame (not yielded).
    pub parallax_steering: bool,
    /// `carControl.assistantLaneSignalId` for a native voice indicator.
    pub assistant_id: String,
    pub accel: f32,
    pub target: f32,
    pub jerk: f32,
    pub curvature: f32,
    pub torque: f32,
    pub angle: f32,
    pub log: Log,
    /// The lateral tuning this frame actually ran with, for the drive log.
    pub applied: AppliedTuning,
    /// Why lateral was on/off and what else was true, for the drive log.
    pub gate: Gate,
    /// Stage 1 PIF shadow learning: what the learner would ask of the gains
    /// (never applied) and, for 5 s after a steering error, the window before
    /// it. Fields of the fork's drive log only.
    pub learn: Option<crate::pif::log::LearnLog>,
    pub event: Option<crate::pif::log::EventLog>,
    pub errors: Vec<String>,
}
pub struct Controls {
    pub config: Config,
    pub interface: ControlInterface,
    pub vm: VehicleModel,
    pub longitudinal: Longitudinal,
    pub lateral: Lateral,
    pub kova: Option<crate::kova::Kova>,
    pub suspend: Suspend,
    pub meb: Option<Pid>,
    pub curvature: f64,
    pub desired: f64,
    /// The curvature aimed at before controlsd's own smoothing
    /// (`controlsState.desiredCurvatureTarget`, lagd's input).
    pub target: f64,
    pub safety_limited: bool,
    pub lateral_startup: openpilot_control_policy::lateral_readiness::Gate,
    pub lateral_started: bool,
    pub lane_lines: bool,
    /// carrot PR580 `lat_err_frames`: angle error above 3 deg in a row.
    pub lat_err_frames: u32,
    /// LanelessCentering's state (see `centering.rs`).
    pub centering: Centering,
    /// LanelessCenteringAuto: the strength learnt on this car (see
    /// `centering_strength.rs`), and a new value for runtime.rs to store.
    pub centering_strength: Strength,
    pub centering_learnt: Option<i32>,
    /// JetlinkLaneChangeBoost's state (see `lane_change_boost.rs`).
    pub lane_change_boost: crate::lane_change_boost::LaneChangeBoost,
    /// CurveCurvGain's state (see `curve_gain.rs`).
    pub curve_gain: crate::curve_gain::CurveGain,
    /// PocketLaneHold's state (see `pocket_hold.rs`).
    pub pocket_hold: crate::pocket_hold::PocketHold,
    /// K9LatLimitUp's state (see `lat_limit.rs`): which curvature limits apply.
    pub lat_limit: crate::lat_limit::LatLimitUp,
    pub turn_speed: i32,
    pub calibration: [f64; 3],
    pub pose: Option<Pose>,
    pub physical_hold: crate::physical_hold::HoldReader,
    /// Stage 1 PIF shadow learner (see pif.rs): reads the loop, writes a log.
    pub pif: crate::pif::Pif,
    /// carrot-wip ParallaxSteering lateral selection (driver/lane-change yield).
    pub parallax_steering: crate::parallax_steering::ParallaxSteering,
    /// carrot-wip `lead_entry` controller observer (longitudinal PID handover).
    pub lead_entry: Option<openpilot_control_policy::lead_entry::LeadEntryPreview>,
    /// Last `SteeringLearnReset` token seen from carrot web (re-read every frame).
    pub learn_reset_seen: Option<String>,
    /// Frame counter for the stopped-cruise-off ControlMode re-read.
    pub kova_sync_frame: u64,
    /// Always-on steering minimum speed pause state (`AlwaysLateralMinSpeed`).
    pub always_min_speed: AlwaysMinSpeed,
    /// Cruise was engaged on the previous frame (the cruise-end edge).
    pub cruise_was_enabled: bool,
}
impl Controls {
    pub fn new(
        config: Config,
        interface: ControlInterface,
        params: &mut impl Parameters,
    ) -> Result<Self, Error> {
        let mut meb = config.meb().then(|| {
            Pid::new(
                Gains {
                    p: Gain {
                        x: vec![10., 40.],
                        y: vec![0., 1.45],
                    },
                    i: Gain {
                        x: vec![10., 40.],
                        y: vec![0., 0.12],
                    },
                    d: Gain::constant(0.),
                    f: 1.,
                },
                [-0.2, 0.2],
            )
        });
        if let Some(pid) = &mut meb {
            pid.multiplicative = Some(Multiplicative {
                previous_override: false,
                factor: 1.,
                min_command: 1e-10,
                reduction_time: 1.,
            });
        }
        let turn_speed = params.integer("AutoTurnControlSpeedTurn")?;
        let openpilot_long = config.openpilot_long;
        let longitudinal = Longitudinal::new(&config, params)?;
        let lateral = Lateral::new(&config, &interface, params)?;
        let vm = VehicleModel::new(config.physical.clone());
        let physical_hold = crate::physical_hold::HoldReader::new(&config);
        // ControlMode is read once here: a change in the web Tools page applies
        // from the next start. None in Rust mode (the default).
        let kova = crate::kova::Kova::new(&config, params)?;
        Ok(Self {
            config,
            interface,
            vm,
            longitudinal,
            lateral,
            kova,
            suspend: Suspend::default(),
            meb,
            curvature: 0.,
            desired: 0.,
            target: 0.,
            safety_limited: false,
            lateral_startup: Default::default(),
            lateral_started: false,
            lane_lines: false,
            lat_err_frames: 0,
            centering: Centering::default(),
            centering_strength: Strength::default(),
            centering_learnt: None,
            lane_change_boost: crate::lane_change_boost::LaneChangeBoost::default(),
            curve_gain: crate::curve_gain::CurveGain::default(),
            pocket_hold: crate::pocket_hold::PocketHold::default(),
            lat_limit: crate::lat_limit::LatLimitUp::new(params),
            turn_speed,
            calibration: [0.; 3],
            pose: None,
            physical_hold,
            // A per-process value: two controlsd runs must not share a counter.
            pif: crate::pif::Pif::new((crate::platform::monotonic() * 1000.) as u64 as u32),
            parallax_steering: crate::parallax_steering::ParallaxSteering::default(),
            lead_entry: openpilot_long
                .then(|| openpilot_control_policy::lead_entry::LeadEntryPreview::new(true)),
            learn_reset_seen: params.string("SteeringLearnReset")?,
            kova_sync_frame: 0,
            always_min_speed: AlwaysMinSpeed::default(),
            cruise_was_enabled: false,
        })
    }
    /// 당근웹 '조향 학습값 초기화' (`SteeringLearnReset`): 웹이 조향 학습값 파일을 지우고 토큰을
    /// 새로 쓰면, 재부팅 없이 이 프로세스의 조향 학습 상태를 기본값으로 되돌린다.
    /// (P·I·F·D 게인과 적용값, 레인리스 센터링 강도, 코바 저속 학습값)
    fn check_learn_reset(&mut self, params: &mut impl Parameters) -> Result<(), Error> {
        let token = params.string("SteeringLearnReset")?;
        if token == self.learn_reset_seen {
            return Ok(());
        }
        self.learn_reset_seen = token.clone();
        if token.is_none() {
            return Ok(());
        }
        self.pif.reset_learning();
        self.lateral.reset_pif();
        self.centering_strength.reset();
        self.centering_learnt = Some(crate::centering_strength::DEFAULT);
        if let Some(kova) = self.kova.as_mut() {
            kova.reset_learned(params)?;
        }
        Ok(())
    }
    pub fn control(
        &mut self,
        input: &Inputs,
        params: &mut impl Parameters,
    ) -> Result<Command, Error> {
        self.check_learn_reset(params)?;
        self.update_pose(input);
        // ControlMode / 코바 세부 스위치: 크루즈를 끄고 정차한 프레임에서만 다시
        // 읽어 재부팅 없이 전환한다 (주행·크루즈 중에는 다음 정차·해제까지 보류).
        self.kova_sync_frame = self.kova_sync_frame.wrapping_add(1);
        let kova_safe =
            !input.selfdrive.enabled && (input.car.standstill || input.car.speed.abs() < 0.1);
        if kova_safe && self.kova_sync_frame.is_multiple_of(20) {
            crate::kova::sync_mode(&mut self.kova, &self.config, params, true)?;
        }
        let cs = &input.car;
        let lateral_ready = self.lateral_startup.update(input.startup_inputs());
        let live = if lateral_ready {
            input.live
        } else {
            input.live.for_inactive(
                input.startup.services.live,
                self.config.physical.steer_ratio,
            )
        };
        let custom_ratio = params.float("CustomSR")?;
        let ratio = drive::steer_ratio(live.ratio, params.float("SteerRatioRate")?, custom_ratio);
        self.vm.update_geometry(input.center_to_front_ratio);
        self.vm.update(maximum(live.stiffness, 0.1), ratio);
        let angle = (cs.steer_angle - live.offset).to_radians();
        self.curvature = -self.vm.curvature(angle, cs.speed, live.roll)?;
        if self.config.angle
            && matches!(self.config.tuning, crate::config::Tuning::Torque(_))
            && input.torque_checks
            && input.torque.use_params
        {
            return Err(Error::Contract(
                "angle controller cannot update torque tuning",
            ));
        }
        self.lateral.live(input);
        let jetlink_lost =
            input.model.jetlink_latched || (input.model.jetlink && !input.model_checks);
        let always_param = params.boolean("AlwaysLateral")?;
        let always = cs.driving_gear && always_param && !jetlink_lost;
        let min_speed_setting = params.integer("AlwaysLateralMinSpeed")?;
        let min_speed_kph = if (0..=60).contains(&min_speed_setting) {
            f64::from(min_speed_setting)
        } else {
            0.
        };
        let cruise = input.selfdrive.active;
        let was_enabled = self.cruise_was_enabled;
        self.cruise_was_enabled = cruise;
        let always_min_paused = self.always_min_speed.pause(
            cs.speed,
            cs.standstill,
            min_speed_kph,
            cruise,
            always,
            was_enabled,
        );
        let below = cs.speed.abs() <= maximum(self.config.min_steer_speed, 0.3);
        let standstill = self.config.brand == "tesla" && self.config.standstill_steering;
        let engaged = input.selfdrive.active || always;
        let steerable = (cs.standstill && standstill) || (!cs.standstill && !below && !always_min_paused);
        let lateral = input.selfdrive.current
            && engaged
            && cs.lat_enabled
            && !cs.fault_temporary
            && !cs.fault_permanent
            && steerable;
        // AlwaysLateral must also stop while manager drains workers for an impact reboot.
        let impact_reboot = params.boolean("ImpactDashcamReboot")?;
        // suspend.update returns "lateral may run". It is called on every frame,
        // exactly as the gate did before this log existed, so its timers (1 s to
        // enter, 0.5 s to release) keep running while lateral is off; the frame
        // was suspended only when it asked for lateral and the timer refused.
        let allowed = self.suspend.update(cs, lateral, params)?;
        let suspended = lateral && !allowed;
        let lateral = allowed && lateral_ready && !input.vehicle_fault && !impact_reboot;
        // The log's reason for this frame: the same checks, in the same order.
        let reason = if lateral {
            Off::Active
        } else if !input.selfdrive.current {
            Off::NoSelfdrive
        } else if !engaged {
            if always_param && !cs.driving_gear {
                Off::AlwaysGear
            } else if always_param && jetlink_lost {
                Off::JetlinkLost
            } else {
                Off::NotEngaged
            }
        } else if !cs.lat_enabled {
            Off::LatDisabled
        } else if cs.fault_temporary {
            Off::FaultTemporary
        } else if cs.fault_permanent {
            Off::FaultPermanent
        } else if !steerable {
            if cs.standstill {
                Off::Standstill
            } else {
                Off::LowSpeed
            }
        } else if suspended {
            Off::Suspended
        } else if !lateral_ready {
            Off::Startup
        } else if input.vehicle_fault {
            Off::VehicleFault
        } else {
            Off::ImpactReboot
        };
        let mut gate_flags = 0u32;
        if cs.steering_pressed {
            gate_flags |= F::PRESSED;
        }
        if cs.gas {
            gate_flags |= F::GAS;
        }
        if cs.brake {
            gate_flags |= F::BRAKE;
        }
        if below {
            gate_flags |= F::BELOW_MIN_SPEED;
        }
        if always_min_paused {
            gate_flags |= F::BELOW_MIN_SPEED;
        }
        if cs.standstill {
            gate_flags |= F::STANDSTILL;
        }
        if !cs.lat_enabled {
            gate_flags |= F::LAT_DISABLED;
        }
        if cs.fault_temporary {
            gate_flags |= F::FAULT_TEMPORARY;
        }
        if cs.fault_permanent {
            gate_flags |= F::FAULT_PERMANENT;
        }
        if suspended {
            gate_flags |= F::SUSPENDED;
        }
        if !lateral_ready {
            gate_flags |= F::STARTUP_NOT_READY;
        }
        if input.vehicle_fault {
            gate_flags |= F::VEHICLE_FAULT;
        }
        if always && !input.selfdrive.active {
            gate_flags |= F::ALWAYS_LATERAL;
        }
        if always_param && jetlink_lost {
            gate_flags |= F::JETLINK_LOST;
        }
        if impact_reboot {
            gate_flags |= F::IMPACT_REBOOT;
        }
        if input.lateral.lane_lines && input.lateral.curvatures.is_empty() {
            gate_flags |= F::LANE_MISSING;
        }
        if !input.model_checks {
            gate_flags |= F::MODEL_STALE;
        }
        if cs.soft_hold {
            gate_flags |= F::SOFT_HOLD;
        }
        if input.distracted {
            gate_flags |= F::DISTRACTED;
        }
        if input.selfdrive.soft_disabling {
            gate_flags |= F::SOFT_DISABLING;
        }
        let longitudinal = input.selfdrive.enabled
            && !input.override_long
            && !input.vehicle_fault
            && !impact_reboot
            && self.config.openpilot_long;
        if !lateral {
            self.lateral.reset();
        }
        if lateral && !self.lateral_started {
            self.desired = self.curvature;
            self.lateral_started = true;
        }
        if !longitudinal {
            self.longitudinal.reset();
        }
        let limits = self.interface.identity.accel_limits(
            self.config.flags,
            cs.speed,
            cs.cruise * (1. / 3.6),
        )?;
        let parallax = crate::parallax::candidate(input, longitudinal, params)?;
        let use_px_steering =
            self.parallax_steering
                .select(input.now, cs, &input.model, parallax, lateral);
        let entry_accel = if let Some(lead_entry) = self.lead_entry.as_mut() {
            use openpilot_control_policy::lead_entry::CRAWL_LIMIT;
            let moving = cs.speed >= CRAWL_LIMIT;
            let allowed = (moving || (lateral && !self.config.pcm_cruise))
                && (!input.selfdrive.enabled
                    || longitudinal
                    || (moving && (cs.gas || self.longitudinal.recent_gas_time > 0.90)))
                && parallax.is_none()
                && !cs.cruise_cancel
                && cs.activate_cruise >= 0
                && input.car_state_fresh;
            let car = input.entry_car();
            let radar = input.entry_radar();
            let plan = input.entry_plan();
            let preview = lead_entry.update(
                &car,
                &radar,
                &plan,
                input.radar_stamp_ns,
                input.now,
                input.radar_fresh && input.plan_fresh,
                allowed,
                longitudinal,
            );
            if longitudinal {
                preview
            } else {
                None
            }
        } else {
            None
        };
        let [accel, target, jerk] = self.longitudinal.update(
            &self.config,
            params,
            longitudinal,
            input,
            parallax,
            limits,
            entry_accel,
        )?;
        self.lane_lines = input.lateral.lane_lines
            && input.carrot.turn_speed.abs() > f64::from(params.integer("UseLaneLineCurveSpeed")?);
        let tau = params.float("LatSmoothSec")? * 0.01;
        let delay = params.float("SteerActuatorDelay")? * 0.01;
        // liveDelay runs from the laneless target to the car's response, so it
        // includes the laneless filter; the lane path below has its own (tau).
        let delay = if delay != 0. {
            delay
        } else if self.config.meb() {
            input.delay
        } else {
            maximum(input.delay - LANELESS_SMOOTH_S, 0.)
        };
        let lag = || {
            drive::lag_adjusted(
                cs.speed,
                delay + tau,
                Plan {
                    psis: &input.lateral.psis,
                    curvatures: &input.lateral.curvatures,
                    distances: &input.lateral.distances,
                },
            )
        };
        // (aim, smoothing time constant applied to it)
        let (aim, filter) = if !lateral {
            (self.curvature, None)
        } else if use_px_steering {
            // Parallax steers in place of the model and of every correction
            // of the model's curvature; the limits below still apply. The
            // ParallaxSteering filter fades out before bends on straights.
            let raw = parallax.map_or(input.model.desired_curvature, |request| request.curvature);
            (
                crate::parallax_steering::ParallaxSteering::target(
                    cs,
                    &input.model,
                    raw,
                    self.desired,
                    0.01,
                ),
                None,
            )
        } else if self.config.meb() {
            if input.lateral.lane_lines && !input.lateral.curvatures.is_empty() {
                (lag()?, Some(tau))
            } else {
                (input.model.desired_curvature, None)
            }
        } else if self.lane_lines {
            if input.lateral.curvatures.is_empty() {
                (self.curvature, None)
            } else {
                (lag()?, Some(tau))
            }
        } else if let Some(kova) = &mut self.kova {
            // Kova mode: the lane-centre correction of KovaPilot's lane
            // centering (above 30 km/h + learned low-speed centring) is the only
            // addition to the model's curvature; the K9 tuning, limits,
            // smoothing and lateral PID/torque below stay the Rust ones.
            let correction = kova.update(input, lateral, params)?;
            let target = input.model.desired_curvature + correction;
            let tau = drive::laneless_curvature_smooth_tau(cs.speed, target, self.desired)?;
            (target, Some(tau))
        } else {
            let model = &input.model;
            let turn_or_lane = model.desire.iter().skip(1).take(4).sum::<f64>() >= 0.2;
            let atc = input.carrot.turn_type.as_str();
            let atc_idle = matches!(atc, "" | "none" | "straight") || atc.ends_with(" prepare");
            let allowed = !model.lane_change && !turn_or_lane && atc_idle && !cs.steering_pressed;
            let setting = params.integer("LanelessCentering")?.max(0);
            let auto = setting > 0 && params.integer("LanelessCenteringAuto")? > 0;
            let strength = if auto {
                self.centering_strength
                    .apply(setting, params.integer("LanelessCenteringLearned")?)
            } else {
                f64::from(setting) * 0.01
            };
            let correction = self.centering.update(&Sample {
                strength,
                limit: f64::from(setting) * 0.01,
                allowed,
                speed: cs.speed,
                model_curvature: model.desired_curvature,
                lane_x: &model.lane_x,
                left_y: &model.left_y,
                right_y: &model.right_y,
                left_prob: model.left_prob,
                right_prob: model.right_prob,
                path_x: &model.path_x,
                path_y: &model.path_y,
            });
            if auto {
                let square = cs.speed.powi(2);
                let learnt = self.centering_strength.learn(&Observation {
                    clear: self.centering.clear,
                    strength,
                    accel: self.centering.accel,
                    commanded: self.desired * square,
                    driven: self.curvature * square,
                });
                self.centering_learnt = learnt.or(self.centering_learnt);
            }
            let boost = self
                .lane_change_boost
                .update(&crate::lane_change_boost::Sample {
                    gain: f64::from(params.integer("JetlinkLaneChangeBoost")?) * 0.01,
                    speed: cs.speed,
                    jetlink: model.jetlink,
                    starting: model.lane_change_starting && !cs.steering_pressed,
                    model_curvature: model.desired_curvature,
                    lane_x: &model.lane_x,
                    left_y: &model.left_y,
                    right_y: &model.right_y,
                    left_prob: model.left_prob,
                    right_prob: model.right_prob,
                });
            let pocket = self.pocket_hold.update(&crate::pocket_hold::Sample {
                strength: f64::from(params.integer("PocketLaneHold")?) * 0.01,
                allowed: !model.lane_change
                    && !turn_or_lane
                    && atc_idle
                    // the pocket is where navigation wants the car
                    && !atc.contains("left")
                    && !atc.starts_with("uturn")
                    && !cs.blinker
                    && !cs.steering_pressed,
                speed: cs.speed,
                model_curvature: model.desired_curvature,
                lane_x: &model.lane_x,
                left_y: &model.left_y,
                right_y: &model.right_y,
                outer_y: &model.outer_y,
                left_prob: model.left_prob,
                right_prob: model.right_prob,
                outer_prob: model.outer_prob,
                path_x: &model.path_x,
                path_y: &model.path_y,
            });
            // K9: the turn and curve gains scale the model request first; the
            // laneless damping below then smooths whatever they produced.
            let turned = crate::turn_gain::apply(
                model.desired_curvature,
                cs.speed,
                f64::from(params.integer("TurnCurvGain")?) * 0.01,
            );
            let curved = self.curve_gain.apply(&crate::curve_gain::Sample {
                // A key table that does not know the setting yet must read as its
                // registry default (100, off) instead of failing the frame.
                gain: f64::from(params.integer_or("CurveCurvGain", 100).unwrap_or(100)) * 0.01,
                speed: cs.speed,
                curvature: turned,
                turn: !atc_idle,
                // JetlinkLaneChangeBoost fades on its own after a change; the
                // curve gain waits for it so the two never add up.
                handover: cs.steering_pressed
                    || model.lane_change
                    || model.lane_change_starting
                    || boost != 0.,
            });
            let target = curved + correction + boost + pocket;
            let tau = drive::laneless_curvature_smooth_tau(cs.speed, target, self.desired)?;
            (target, Some(tau))
        };
        self.target = aim;
        let new = match filter {
            Some(tau) => smooth(aim, self.desired, tau),
            None => aim,
        };
        if !lateral || self.lane_lines || self.config.meb() || use_px_steering {
            self.centering = Centering::default();
            self.centering_strength.pause();
            self.lane_change_boost = crate::lane_change_boost::LaneChangeBoost::default();
            self.curve_gain = crate::curve_gain::CurveGain::default();
            self.pocket_hold = crate::pocket_hold::PocketHold::default();
            if let Some(kova) = &mut self.kova {
                // The release save KovaPilot makes when latActive goes false:
                // reset alone would drop the last learned values.
                kova.release(params)?;
            }
        }
        let lat_limit_up = self
            .lat_limit
            .step(params, cs.speed, self.desired, live.roll)?;
        let (desired, curvature_limited) =
            drive::clip_curvature(cs.speed, self.desired, new, live.roll, lat_limit_up)?;
        self.desired = desired;
        let mut curvature = desired;
        if let Some(pid) = &mut self.meb {
            if !lateral {
                pid.reset();
            } else {
                let compensation = -self.vm.roll(live.roll, cs.speed)?;
                let no_roll = -self.vm.curvature(angle, cs.speed, 0.)?;
                let mut actual = no_roll - compensation;
                if let Some(pose) = &self.pose {
                    if cs.speed > 5. {
                        actual = interp(
                            cs.speed,
                            &[2., 5.],
                            &[actual, pose.angular[2] / maximum(cs.speed, 0.1)],
                        )?;
                    }
                }
                let mut step = Step::new(desired - actual, cs.speed, desired - compensation);
                step.freeze = self.safety_limited || cs.speed < 5. || cs.steering_pressed;
                step.driver_override = cs.steering_pressed;
                curvature = pid.update(step)? + (cs.steer_curvature - no_roll);
            }
        }
        // What the P·I·F·D learner would like the gains to be (LateralPifApply
        // on, enough evidence, this frame gated off => None = hold).
        let pif_enabled = self.pif.apply_enabled();
        let pif_target = self.pif.apply_target();
        let (torque, angle, log) = self.lateral.update(
            &self.interface,
            params,
            crate::lateral::Request {
                config: &self.config,
                vm: &self.vm,
                input,
                live: &live,
                active: lateral,
                curvature: desired,
                limited: self.safety_limited,
                curvature_limited,
                pif_enabled,
                pif_target,
            },
        )?;
        if log.saturated {
            gate_flags |= F::SATURATED;
        }
        if curvature_limited {
            gate_flags |= F::CURVATURE_LIMITED;
        }
        if self.safety_limited {
            gate_flags |= F::SAFETY_LIMITED;
        }
        // What the drive actually ran with: the torque table in hand (car's,
        // LateralTorque* or the live estimate, see Lateral::record), and the
        // ratio/delay/geometry/smoothing this frame used. NaN where this kind
        // of tuning has no such value.
        let held = self.lateral.applied;
        // The estimate the table actually holds (Lateral::record marks the
        // source where the coefficients change), not merely "the param is on".
        if held.source == 1 {
            gate_flags |= F::LIVE_TORQUE;
        }
        let applied = AppliedTuning {
            custom: held.custom,
            custom_gains: held.custom_gains,
            lat_accel_factor: held.factor,
            friction: held.friction,
            kp: held.p,
            ki: held.i,
            kf: held.f,
            kd: held.d,
            custom_steer_ratio: if custom_ratio.is_finite() {
                custom_ratio.round() as i32
            } else {
                0
            },
            steer_ratio: self.vm.steer_ratio as f32,
            steer_actuator_delay: delay as f32,
            center_to_front_ratio: if self.vm.physical.wheelbase > 0. {
                (self.vm.physical.center_front / self.vm.physical.wheelbase) as f32
            } else {
                f32::NAN
            },
            lat_smooth_sec: tau as f32,
            lat_accel_offset: held.offset,
            stiffness_factor: maximum(live.stiffness, 0.1) as f32,
            angle_offset_deg: live.offset as f32,
            roll: live.roll as f32,
            live_delay: input.delay as f32,
            nnff: self.interface.use_nnff,
            nnff_lite: self.interface.use_nnff_lite,
            source: held.source,
        };
        let gate = Gate {
            reason,
            flags: gate_flags,
            // Only while the controller is steering: an inactive frame has no
            // aim to be in error against.
            angle_error_deg: if lateral {
                (angle - cs.steer_angle) as f32
            } else {
                f32::NAN
            },
            curvature_error: if lateral {
                (desired - self.curvature) as f32
            } else {
                f32::NAN
            },
        };
        // The shadow learner sees this frame's numbers and writes its own log.
        // It has no handle on the PID, the torque table or `command`: the
        // sample is a copy, and the two snapshots below are the only outputs.
        let sample = crate::pif::Sample {
            speed: cs.speed,
            yaw_rate: cs.yaw_rate,
            steer_angle: cs.steer_angle,
            steer_rate: cs.steer_rate,
            steer_torque: cs.steer_torque,
            steer_torque_eps: cs.steer_torque_eps,
            blinker: cs.blinker,
            pressed: cs.steering_pressed,
            active: lateral,
            custom: held.custom,
            model_checks: input.model_checks,
            fault_temporary: cs.fault_temporary,
            fault_permanent: cs.fault_permanent,
            can_valid: cs.can_valid,
            can_timeout: cs.can_timeout,
            sensors_invalid: cs.sensors_invalid,
            invalid_lkas: cs.invalid_lkas,
            low_speed_alert: cs.low_speed_alert,
            saturated: log.saturated,
            limited: self.safety_limited,
            curvature_limited,
            safety_limited: self.safety_limited,
            factor: f64::from(held.factor),
            friction: f64::from(held.friction),
            gain_p: f64::from(held.p),
            gain_i: f64::from(held.i),
            gain_f: f64::from(held.f),
            gain_d: f64::from(held.d),
            delay,
            nnff: self.interface.use_nnff || self.interface.use_nnff_lite,
            error: log.error,
            p: log.p,
            i: log.i,
            f: log.f,
            u_req: log.output,
            u_can: input.output_torque,
            can_raw: input.output_can,
            curvature: desired,
            curvature_actual: self.curvature,
            actual_accel: log.actual_accel,
            steer_ratio: self.vm.steer_ratio,
            lateral_flags: gate_flags,
        };
        let pif = self.pif.update(&sample, params);
        let route = input.model.assistant_route.as_str();
        let native_voice = route == "native" && !input.model.assistant_id.is_empty() && lateral;
        let lane_lamps = input.selfdrive.current
            && input.model.lane_change
            && (matches!(route, "" | "ordinary") || native_voice);
        let mut command = Command {
            enabled: input.selfdrive.enabled && !impact_reboot,
            lateral,
            longitudinal,
            // carrot voice_indicator.set_lane_change_blinkers: only ordinary or
            // admitted native voice maneuvers drive the lane-change lamps.
            left: lane_lamps && input.model.lane_left,
            right: lane_lamps && input.model.lane_right,
            parallax: parallax
                .is_some_and(|r| !r.decel_only() || self.longitudinal.parallax_trim > 0.),
            parallax_steering: self.parallax_steering.active,
            assistant_id: if native_voice {
                input.model.assistant_id.clone()
            } else {
                String::new()
            },
            accel: accel as f32,
            target: target as f32,
            jerk: jerk as f32,
            curvature: curvature as f32,
            torque: torque as f32,
            angle: angle as f32,
            log,
            applied,
            gate,
            learn: pif.learn,
            event: pif.event,
            errors: Vec::new(),
        };
        crate::sanitize::apply(&mut command, self.longitudinal.state)?;
        Ok(command)
    }
}

#[cfg(test)]
mod always_min_speed_tests {
    use super::AlwaysMinSpeed;

    #[test]
    fn pauses_below_the_setting_and_resumes_with_hysteresis() {
        let mut state = AlwaysMinSpeed::default();
        // Limit 30 km/h, cruise off, always-on steering on.
        assert!(state.pause(8.0, false, 30., false, true, false)); // 28.8 km/h
        assert!(state.pause(8.9, false, 30., false, true, false)); // 32.0: still latched (< 33)
        assert!(!state.pause(9.2, false, 30., false, true, false)); // 33.1: resumes
        assert!(!state.pause(8.5, false, 30., false, true, false)); // 30.6: above the setting
        assert!(state.pause(8.2, false, 30., false, true, false)); // 29.5: pauses again
    }

    #[test]
    fn cruise_or_zero_setting_never_pauses_and_resets_the_latch() {
        let mut state = AlwaysMinSpeed::default();
        assert!(state.pause(5.0, false, 30., false, true, false));
        // Cruise engaged: not looked at, latch cleared.
        assert!(!state.pause(5.0, false, 30., true, true, false));
        assert!(state.pause(5.0, false, 30., false, true, false)); // 18 km/h below 30: pauses fresh
        assert!(!state.pause(5.0, false, 0., false, true, false)); // setting 0: as before
        assert!(!state.pause(5.0, false, 30., false, false, false)); // always-lateral off
        assert!(!state.pause(5.0, false, 30., true, true, true));
    }

    #[test]
    fn cruise_ending_below_the_setting_carries_until_stopped_or_fast_enough() {
        let mut state = AlwaysMinSpeed::default();
        // Cruise was on at 20 km/h and ends below the 30 km/h setting.
        assert!(!state.pause(5.5, false, 30., false, true, true));
        assert!(!state.pause(2.0, false, 30., false, true, false));
        // Stopped ends the carry; the rule below then pauses.
        assert!(state.pause(2.0, true, 30., false, true, false));

        let mut state = AlwaysMinSpeed::default();
        assert!(!state.pause(5.0, false, 30., false, true, true));
        assert!(!state.pause(9.2, false, 30., false, true, false)); // 33.1: carry over
        assert!(!state.pause(9.1, false, 30., false, true, false)); // 32.8 above the setting
        assert!(state.pause(8.2, false, 30., false, true, false)); // 29.5 below it
    }
}
