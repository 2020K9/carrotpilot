//! What the lateral controller actually applied this frame, and why it was off.
//!
//! `carParams` states what the drive started with; the tuning a drive really
//! ran with comes from the params store (LateralTorqueCustom, LateralTorque*,
//! CustomSR, SteerActuatorDelay, CenterToFrontRatio, LatSmoothSec) and from
//! liveParameters/torque, all read while driving. The audit
//! (`device-automation/payloads/comma-k9-tuning-audit-*.py`) can only report
//! what a log carries, so every value that decides the torque and the aim is
//! published per frame through `ControlState.lateralTuning`, together with the
//! one reason lateral control was off (`lateralOffReason`) and every lateral
//! condition that was true (`lateralFlags`).
//!
//! The numbers here are wire contract: they are mirrored verbatim in that
//! audit's ANALYZE program (LATERAL_OFF / LATERAL_FLAG tables) and documented
//! in docs/k9-lateral-audit-log.md. A change on one side is a change on both.

/// `ControlsState.lateralOffReason`: the first check that held lateral off,
/// in the order `controller::control` evaluates them. `active` means the
/// controller was steering this frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Off {
    Active = 0,
    NoSelfdrive = 1,
    NotEngaged = 2,
    AlwaysGear = 3,
    JetlinkLost = 4,
    LatDisabled = 5,
    FaultTemporary = 6,
    FaultPermanent = 7,
    Standstill = 8,
    LowSpeed = 9,
    Suspended = 10,
    Startup = 11,
    VehicleFault = 12,
    ImpactReboot = 13,
}

impl Off {
    pub fn code(self) -> i32 {
        self as i32
    }
}

impl Default for Off {
    fn default() -> Self {
        Self::Active
    }
}

/// `ControlsState.lateralFlags` bits: every condition true in that frame, so a
/// release or an override is attributable even when several hold at once.
pub mod flags {
    /// Driver is holding the wheel (carState.steeringPressed).
    pub const PRESSED: u32 = 1 << 0;
    /// Accelerator pressed: a longitudinal override, and a reason selfdrived
    /// may leave the engaged state.
    pub const GAS: u32 = 1 << 1;
    /// Brake pressed.
    pub const BRAKE: u32 = 1 << 2;
    /// The steer-limit timer filled (lateral.rs saturation): the controller has
    /// been asking for more than the car delivers for steerLimitTimer seconds.
    pub const SATURATED: u32 = 1 << 3;
    /// drive::clip_curvature clamped the aim: the curvature wanted was not
    /// allowed at this speed, so the car cannot be asked for it.
    pub const CURVATURE_LIMITED: u32 = 1 << 4;
    /// self.safety_limited: the plan is under a safety limit.
    pub const SAFETY_LIMITED: u32 = 1 << 5;
    /// Below minSteerSpeed (or the 0.3 m/s floor).
    pub const BELOW_MIN_SPEED: u32 = 1 << 6;
    pub const STANDSTILL: u32 = 1 << 7;
    /// carState latEnabled false: LKAS off in the car.
    pub const LAT_DISABLED: u32 = 1 << 8;
    pub const FAULT_TEMPORARY: u32 = 1 << 9;
    pub const FAULT_PERMANENT: u32 = 1 << 10;
    /// LatSuspendAngleDeg hold: the driver held the wheel at a large angle.
    pub const SUSPENDED: u32 = 1 << 11;
    /// Lateral readiness gate has not passed yet.
    pub const STARTUP_NOT_READY: u32 = 1 << 12;
    pub const VEHICLE_FAULT: u32 = 1 << 13;
    /// AlwaysLateral is the path holding lateral on (selfdrive not engaged).
    pub const ALWAYS_LATERAL: u32 = 1 << 14;
    /// The model/JetLink link is lost while AlwaysLateral asked for lateral.
    pub const JETLINK_LOST: u32 = 1 << 15;
    pub const IMPACT_REBOOT: u32 = 1 << 16;
    /// Lane mode asked for lane lines but the plan carries no solution.
    pub const LANE_MISSING: u32 = 1 << 17;
    /// The live torque estimate is being applied (custom table off).
    pub const LIVE_TORQUE: u32 = 1 << 18;
    /// The modelV2 checks are not fresh: the plan the controller follows is old.
    pub const MODEL_STALE: u32 = 1 << 19;
    /// softHold from the car (carState.softHold).
    pub const SOFT_HOLD: u32 = 1 << 20;
    /// Driver monitoring reports the driver distracted (a soft-disable path).
    pub const DISTRACTED: u32 = 1 << 21;
    /// selfdrived is soft-disabling: a fault took engagement away.
    pub const SOFT_DISABLING: u32 = 1 << 22;
}

/// `ControlsState.lateralTuning`: the tuning that ran, not the tuning stored.
/// NaN means "no such value this frame" and is reported as "-".
#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    pub custom: i32,
    pub custom_gains: bool,
    pub lat_accel_factor: f32,
    pub friction: f32,
    pub kp: f32,
    pub ki: f32,
    pub kf: f32,
    pub kd: f32,
    pub custom_steer_ratio: i32,
    pub steer_ratio: f32,
    pub steer_actuator_delay: f32,
    pub center_to_front_ratio: f32,
    pub lat_smooth_sec: f32,
    pub lat_accel_offset: f32,
    pub stiffness_factor: f32,
    pub angle_offset_deg: f32,
    pub roll: f32,
    pub live_delay: f32,
    pub nnff: bool,
    pub nnff_lite: bool,
    /// 0 = carParams torque table, 1 = live estimate, 2 = LateralTorque* keys.
    pub source: i32,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            custom: 0,
            custom_gains: false,
            lat_accel_factor: f32::NAN,
            friction: f32::NAN,
            kp: f32::NAN,
            ki: f32::NAN,
            kf: f32::NAN,
            kd: f32::NAN,
            custom_steer_ratio: 0,
            steer_ratio: f32::NAN,
            steer_actuator_delay: f32::NAN,
            center_to_front_ratio: f32::NAN,
            lat_smooth_sec: f32::NAN,
            lat_accel_offset: f32::NAN,
            stiffness_factor: f32::NAN,
            angle_offset_deg: f32::NAN,
            roll: f32::NAN,
            live_delay: f32::NAN,
            nnff: false,
            nnff_lite: false,
            source: 0,
        }
    }
}

/// `lateralOffReason` + `lateralFlags` + the aim error of the same frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Gate {
    pub reason: Off,
    pub flags: u32,
    pub angle_error_deg: f32,
    pub curvature_error: f32,
}
