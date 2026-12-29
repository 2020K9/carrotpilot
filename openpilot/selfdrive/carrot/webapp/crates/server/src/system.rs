//! Assemble the system overview without reading or modifying stock controls.
mod modem;

use crate::{settings::network::NetworkSource, telemetry::Telemetry};
use carrot_platform::{Params, ReadError, SystemFiles};
use carrot_protocol::{
    stream::{Reading, StateTopic},
    system::{DiagnosticState, SystemRuntime, SystemSnapshot},
};
use std::{path::Path, sync::Arc};

#[derive(Clone)]
pub struct SystemSource(Arc<Host>);

struct Host {
    files: SystemFiles,
    models: carrot_platform::models::ModelFiles,
    modem: modem::ModemSource,
}

impl SystemSource {
    /// Only a device host opts into kernel and modem reads. Paths are host config.
    pub fn new(root: &Path, models: &Path, catalog: &Path) -> Self {
        Self(Arc::new(Host {
            files: SystemFiles::new(root, models, catalog),
            models: carrot_platform::models::ModelFiles::new(root, models, catalog),
            modem: modem::ModemSource::new(root),
        }))
    }

    pub(crate) fn device_type(&self) -> Result<String, ReadError> {
        self.0.files.device_type()
    }

    /// Shares the modem cache with the overview. Absence and failure are both unknown here.
    pub(crate) fn sim_state(&self) -> Option<String> {
        let mut data = SystemSnapshot::default();
        data.identity.device_type = self.device_type().ok();
        self.0.modem.populate(&mut data);
        data.connectivity.sim_state
    }
}

fn read<T>(failed: &mut Vec<String>, field: &str, result: Result<T, ReadError>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(ReadError::MissingFile | ReadError::MissingKey) => None,
        Err(_) => {
            failed.push(field.to_owned());
            None
        }
    }
}

/// Which of the two boot selections to name. A loading GPU already counts.
/// Our drivingd selects its own model by the `InternalDrivingModel` index.
fn boot_model(params: &Params, host: &SystemSource) -> Result<Option<String>, ReadError> {
    use carrot_platform::models::InternalDriving;
    let flag = |name| params.setting_int(name).ok().map(|value| value == 1);
    let gpu = match (flag("UsbGpuActive"), flag("UsbGpuLoading")) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (active, _) => active,
    };
    if host.0.files.external_model(gpu) {
        return host.0.files.boot_model(true);
    }
    let index = params.setting_int("InternalDrivingModel").unwrap_or(0);
    Ok(Some(InternalDriving::selected(index).name.to_owned()))
}

pub(crate) fn snapshot(
    params: &Params,
    data_root: Option<&Path>,
    host: Option<&SystemSource>,
    network: Option<&NetworkSource>,
    telemetry: &Telemetry,
) -> SystemSnapshot {
    let mut data = SystemSnapshot::default();
    let errors = &mut data.failed_fields;
    let mut param = |field, key| read(errors, field, params.system_text(key)).flatten();
    data.identity.dongle_id = param("dongle_id", "DongleId");
    data.identity.hardware_serial = param("hardware_serial", "HardwareSerial");
    data.identity.position = param("position", "DevicePosition");
    data.software.version = param("version", "Version");
    data.software.branch = param("branch", "GitBranch");
    data.software.commit = param("commit", "GitCommit");
    data.software.commit_date = param("commit_date", "GitCommitDate");
    if let Some(root) = data_root {
        data.software.last_update =
            read(errors, "last_update", SystemFiles::last_update(root)).flatten();
    }
    if let Some(source) = host {
        let files = &source.0.files;
        data.identity.device_type = read(errors, "device_type", files.device_type());
        if data.identity.hardware_serial.is_none()
            && !errors.iter().any(|name| name == "hardware_serial")
        {
            data.identity.hardware_serial =
                read(errors, "hardware_serial", files.serial()).flatten();
        }
        data.runtime.uptime_seconds = read(errors, "uptime_seconds", files.uptime_seconds());
        data.runtime.boot_time = read(errors, "boot_time", files.boot_time());
        data.software.model = read(errors, "model", boot_model(params, source)).flatten();
    }
    if let Some(network) = network {
        data.connectivity.ipv4 = read(errors, "ipv4", network.address()).flatten();
    }
    if let Some(SystemSource(host)) = host {
        host.modem.populate(&mut data);
    }

    // Sample after all potentially blocking host reads. Share the WS expiry clock.
    diagnostics(telemetry, &mut data.runtime, &mut data.identity.device_type);
    data
}

/// Build the support summary at the source. It never reads the modem, network,
/// hardware identifiers, settings, console or tmux history.
pub(crate) fn report(
    params: &Params,
    host: Option<&SystemSource>,
    telemetry: &Telemetry,
) -> Result<carrot_protocol::diagnostics::DiagnosticDocument, carrot_protocol::ErrorCode> {
    let mut lines = Vec::new();
    for (field, key) in [
        ("version", "Version"),
        ("branch", "GitBranch"),
        ("commit", "GitCommit"),
    ] {
        if let Ok(Some(value)) = params.system_text(key) {
            let text = if key == "GitCommit" && value.bytes().all(|b| b.is_ascii_hexdigit()) {
                value.chars().take(9).collect()
            } else {
                crate::diagnostics::masked(&value)
            };
            lines.push(format!("{field}: {text}"));
        }
    }
    let mut runtime = SystemRuntime::default();
    // Values our setup uses: drivingd's internal model, JetLink host, ONNX
    // compute and the controller mode. Each is omitted when unread.
    if let Ok(index) = params.setting_int("InternalDrivingModel") {
        let model = carrot_platform::models::InternalDriving::selected(index);
        lines.push(format!("internal_model: {}", model.id));
    }
    if let Ok(status) = params.read_text("InternalDrivingModelStatus", 4096) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&status) {
            let clean = |key: &str| {
                value[key]
                    .as_str()
                    .filter(|text| !text.contains(char::is_control))
                    .map(|text| crate::diagnostics::masked(text))
            };
            if let Some(running) = clean("running") {
                lines.push(format!("internal_running: {running}"));
            }
            if let Some(error) = clean("error") {
                lines.push(format!("internal_error: {error}"));
            }
        }
    }
    for (field, key) in [
        ("control_mode", "ControlMode"),
        ("onnx_compute_mode", "OnnxComputeMode"),
        ("carrot_web_mode", "CarrotWebMode"),
    ] {
        if let Ok(value) = params.setting_int(key) {
            lines.push(format!("{field}: {value}"));
        }
    }
    if let Some(source) = host {
        if let Ok(Some(model)) = boot_model(params, source) {
            lines.push(format!("model: {}", crate::diagnostics::masked(&model)));
        }
        let host = &source.0;
        runtime.uptime_seconds = host.files.uptime_seconds().ok();
        if let Some(link) = host.models.jetlink() {
            use carrot_platform::models::jetlink::{Host as LinkHost, Severity};
            let kind = match link.host {
                LinkHost::Jetson => "jetson",
                LinkHost::Mac => "mac",
                LinkHost::Ios => "ios",
                LinkHost::Android => "android",
                LinkHost::Other => "other",
            };
            let severity = match link.severity {
                Severity::Ok => "ok",
                Severity::Warning => "warning",
                Severity::Error => "error",
                Severity::Unknown => "unknown",
            };
            let mut line = format!(
                "jetlink: state={} host={kind} severity={severity} active={}",
                link.state, link.active
            );
            if let Some(temp) = link.temperature {
                line.push_str(&format!(" temp_c={temp:.1}"));
            }
            lines.push(line);
        }
    }
    diagnostics(telemetry, &mut runtime, &mut None);
    if let Some(seconds) = runtime.uptime_seconds {
        lines.push(format!("uptime_s: {seconds}"));
    }
    if let Some(temp) = runtime.cpu_temp_c {
        lines.push(format!("cpu_temp_c: {temp:.1}"));
    }
    if let Some(percent) = runtime.memory_usage_percent {
        lines.push(format!("memory_used_pct: {percent}"));
    }
    if let Some(percent) = runtime.free_space_percent {
        lines.push(format!("disk_free_pct: {percent:.1}"));
    }
    if lines.is_empty() {
        return Err(carrot_protocol::ErrorCode::Unavailable);
    }
    Ok(carrot_protocol::diagnostics::DiagnosticDocument {
        content: lines.join("\n"),
    })
}

fn diagnostics(
    telemetry: &Telemetry,
    runtime: &mut SystemRuntime,
    device_type: &mut Option<String>,
) {
    let Some(sample) = telemetry
        .snapshot(&[StateTopic::DeviceState], &mut Default::default(), true)
        .and_then(|mut samples| samples.pop())
    else {
        return;
    };
    if sample.stale {
        runtime.state = DiagnosticState::Stale;
    } else if let Some(Reading::Device {
        cpu_temp_c,
        memory_usage_percent,
        free_space_percent,
        device_type: name,
        ..
    }) = sample.payload
    {
        runtime.state = DiagnosticState::Live;
        runtime.memory_usage_percent = memory_usage_percent.filter(|v| (0..=100).contains(v));
        runtime.free_space_percent = free_space_percent.filter(|v| (0.0..=100.0).contains(v));
        runtime.cpu_temp_c = cpu_temp_c
            .into_iter()
            .flatten()
            .filter(|v| v.is_finite())
            .reduce(f32::max);
        if device_type.is_none() && !name.trim().is_empty() && !name.contains(char::is_control) {
            *device_type = Some(name);
        }
    } else {
        runtime.state = DiagnosticState::Invalid;
    }
}
