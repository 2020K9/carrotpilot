//! Controller selection (rust controller or Kova) and the Kova switches.
//!
//! controlsd and plannerd read these Params keys every cycle, so a saved value
//! is applied right away without waiting for the car to be parked or cruise to
//! be off, and a mode change also swaps the per-mode settings profiles. They are
//! not part of the settings catalog.
use super::*;
use carrot_protocol::control::{ControlModePatch, ControlModeStatus, KovaSwitchPatch};
use std::collections::BTreeMap;

pub(in crate::http) const CONTROL_MODE: &str = "/api/v1/system/control-mode";
pub(in crate::http) const KOVA_SWITCH: &str = "/api/v1/system/kova";
pub(in crate::http) const KOVA_RESET: &str = "/api/v1/system/kova/reset";

const MODE_KEY: &str = "ControlMode";
const LEARNED_KEY: &str = "KovaLaneCenteringLearned";
const INTERNAL_KEY: &str = "InternalDrivingModel";

/// The five Kova switches in the order the page shows them. Missing is on,
/// the same default as the Params declaration.
pub(in crate::http) const KOVA_SWITCHES: [&str; 5] = [
    "KovaLaneCentering",
    "KovaLowSpeedCentering",
    "KovaCurveSlowdown",
    "KovaApproachSlowdown",
    "KovaLaunchProfile",
];

#[cfg(unix)]
fn status_from(params: &Params) -> ControlModeStatus {
    let mode = params
        .setting_int(MODE_KEY)
        .ok()
        .filter(|mode| matches!(mode, 1 | 2))
        .unwrap_or(1);
    let mut kova = BTreeMap::new();
    for name in KOVA_SWITCHES {
        let enabled = params
            .setting_int(name)
            .ok()
            .map(|value| value != 0)
            .unwrap_or(true);
        kova.insert(name.to_owned(), enabled);
    }
    let learned = params.read_text(LEARNED_KEY, 64 * 1024).is_ok();
    ControlModeStatus {
        mode,
        kova,
        learned,
    }
}

#[cfg(unix)]
impl SettingsSource {
    fn control_writer(&self) -> Result<carrot_platform::SettingsWriter, ErrorCode> {
        let root = self
            .writer(Writer::Settings)
            .ok_or(ErrorCode::Unavailable)?;
        carrot_platform::SettingsWriter::open(&root.dir, &root.prefix)
            .map_err(|_| ErrorCode::Unavailable)
    }

    fn write_control(
        &self,
        write: impl FnOnce(&carrot_platform::SettingsWriter) -> Result<(), ErrorCode>,
    ) -> Result<ControlModeStatus, ErrorCode> {
        let writer = self.control_writer()?;
        write(&writer)?;
        Ok(status_from(writer.params()))
    }

    pub(in crate::http) fn control_status(&self) -> Result<ControlModeStatus, ErrorCode> {
        Ok(status_from(&self.params()?))
    }

    pub(in crate::http) fn change_control_mode(
        &self,
        patch: ControlModePatch,
    ) -> Result<ControlModeStatus, ErrorCode> {
        if !matches!(patch.mode, 1 | 2) {
            return Err(ErrorCode::InvalidRequest);
        }
        self.write_control(|writer| {
            writer
                .put_param(MODE_KEY, &patch.mode.to_string())
                .map_err(|_| ErrorCode::Unavailable)
        })
    }

    pub(in crate::http) fn change_kova_switch(
        &self,
        patch: KovaSwitchPatch,
    ) -> Result<ControlModeStatus, ErrorCode> {
        if !KOVA_SWITCHES.contains(&patch.name.as_str()) {
            return Err(ErrorCode::InvalidRequest);
        }
        self.write_control(|writer| {
            writer
                .put_param(&patch.name, if patch.enabled { "1" } else { "0" })
                .map_err(|_| ErrorCode::Unavailable)
        })
    }

    pub(in crate::http) fn reset_kova_learning(&self) -> Result<ControlModeStatus, ErrorCode> {
        self.write_control(|writer| {
            writer
                .remove_param(LEARNED_KEY)
                .map_err(|_| ErrorCode::Unavailable)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| ErrorCode::Unavailable)?;
            writer
                .put_param("KovaLaneCenteringReset", &now.as_nanos().to_string())
                .map_err(|_| ErrorCode::Unavailable)
        })
    }

    /// Select one of the comma's own driving models. drivingd reads
    /// `InternalDrivingModel` as an index and reports what actually ran in
    /// `InternalDrivingModelStatus`, so the choice is written there.
    pub(in crate::http) fn select_internal_driving(
        &self,
        id: &str,
        expected: &str,
    ) -> Result<(), ErrorCode> {
        use carrot_platform::models::{
            INTERNAL_DRIVING, InternalDriving, internal_bundle_available,
        };
        let root = self
            .writer(Writer::Settings)
            .ok_or(ErrorCode::Unavailable)?;
        let writer = carrot_platform::SettingsWriter::open(&root.dir, &root.prefix)
            .map_err(|_| ErrorCode::Unavailable)?;
        let params = writer.params();
        let current = InternalDriving::selected(params.setting_int(INTERNAL_KEY).unwrap_or(0));
        if current.id != expected {
            return Err(ErrorCode::Conflict);
        }
        let index = InternalDriving::index_of(id).ok_or(ErrorCode::InvalidRequest)?;
        let model = &INTERNAL_DRIVING[index];
        if id == "scarab" {
            let repository = self
                .models
                .as_ref()
                .map(|files| files.repository().to_path_buf())
                .ok_or(ErrorCode::Unavailable)?;
            if !internal_bundle_available(&repository, model.directory) {
                return Err(ErrorCode::Conflict);
            }
        }
        writer
            .put_param(INTERNAL_KEY, &index.to_string())
            .map_err(|_| ErrorCode::Unavailable)?;
        Ok(())
    }
}

#[cfg_attr(feature = "openapi", utoipa::path(get, path = CONTROL_MODE, responses(
    (status = 200, description = "Saved controller mode, Kova switches and learned state", body = ControlModeStatus),
    (status = "default", description = "Request failed", body = ApiError, content_type = "application/problem+json")
)))]
pub(in crate::http) async fn read_control_mode(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
) -> Response {
    #[cfg(unix)]
    return execute(id, move || source.control_status()).await;
    #[cfg(not(unix))]
    unsupported(id, source)
}

#[cfg_attr(feature = "openapi", utoipa::path(patch, path = CONTROL_MODE, request_body = ControlModePatch, responses(
    (status = 200, description = "Verified controller mode", body = ControlModeStatus),
    (status = "default", description = "Request failed", body = ApiError, content_type = "application/problem+json")
)))]
pub(in crate::http) async fn change_control_mode(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
    input: Result<Json<ControlModePatch>, JsonRejection>,
) -> Response {
    let input = match input {
        Ok(Json(data)) => data,
        Err(error) => return crate::http::invalid_json(id, error),
    };
    #[cfg(unix)]
    return execute(id, move || source.change_control_mode(input)).await;
    #[cfg(not(unix))]
    unsupported(id, (source, input))
}

#[cfg_attr(feature = "openapi", utoipa::path(patch, path = KOVA_SWITCH, request_body = KovaSwitchPatch, responses(
    (status = 200, description = "Verified Kova switches", body = ControlModeStatus),
    (status = "default", description = "Request failed", body = ApiError, content_type = "application/problem+json")
)))]
pub(in crate::http) async fn change_kova_switch(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
    input: Result<Json<KovaSwitchPatch>, JsonRejection>,
) -> Response {
    let input = match input {
        Ok(Json(data)) => data,
        Err(error) => return crate::http::invalid_json(id, error),
    };
    #[cfg(unix)]
    return execute(id, move || source.change_kova_switch(input)).await;
    #[cfg(not(unix))]
    unsupported(id, (source, input))
}

#[cfg_attr(feature = "openapi", utoipa::path(post, path = KOVA_RESET, responses(
    (status = 200, description = "Learned low-speed centring correction removed", body = ControlModeStatus),
    (status = "default", description = "Request failed", body = ApiError, content_type = "application/problem+json")
)))]
pub(in crate::http) async fn reset_kova_learning(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
) -> Response {
    #[cfg(unix)]
    return execute(id, move || source.reset_kova_learning()).await;
    #[cfg(not(unix))]
    unsupported(id, source)
}
