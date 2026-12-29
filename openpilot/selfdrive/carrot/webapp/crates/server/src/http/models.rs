use super::{RequestId, SettingsSource, invalid_json};
use axum::{Extension, Json, extract::rejection::JsonRejection, response::Response};
#[cfg(feature = "openapi")]
use carrot_protocol::ApiError;
#[cfg(any(unix, feature = "openapi"))]
use carrot_protocol::models::ModelSnapshot;
use carrot_protocol::models::{ModelRetry, ModelSelection};

pub(super) const MODELS: &str = "/api/v1/system/models";
pub(super) const MODEL_RETRY: &str = "/api/v1/system/models/retry";

#[cfg_attr(not(unix), allow(dead_code))]
enum Operation {
    Read,
    Select(ModelSelection),
    Retry(ModelRetry),
}

async fn run(id: RequestId, source: SettingsSource, op: Operation) -> Response {
    #[cfg(unix)]
    return super::settings::execute(id, move || snapshot(source, op)).await;
    #[cfg(not(unix))]
    {
        let _ = (source, op);
        super::failure(
            id,
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            carrot_protocol::ErrorCode::Unavailable,
        )
    }
}

#[cfg_attr(feature = "openapi", utoipa::path(get, path = MODELS, responses(
    (status = 200, description = "Boot selections, pending preferences and eGPU evidence", body = ModelSnapshot),
    (status = "default", description = "Request failed", body = ApiError, content_type = "application/problem+json")
)))]
pub(super) async fn get_models(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
) -> Response {
    run(id, source, Operation::Read).await
}

#[cfg_attr(feature = "openapi", utoipa::path(patch, path = MODELS, request_body = ModelSelection, responses(
    (status = 200, description = "Next boot selection verified on disk", body = ModelSnapshot),
    (status = "default", description = "Request failed", body = ApiError, content_type = "application/problem+json")
)))]
pub(super) async fn select_model(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
    body: Result<Json<ModelSelection>, JsonRejection>,
) -> Response {
    match body {
        Ok(Json(change)) => run(id, source, Operation::Select(change)).await,
        Err(error) => invalid_json(id, error),
    }
}

#[cfg_attr(feature = "openapi", utoipa::path(post, path = MODEL_RETRY, request_body = ModelRetry, responses(
    (status = 200, description = "Verification queued for the existing installer on a subsequent boot", body = ModelSnapshot),
    (status = "default", description = "Request failed", body = ApiError, content_type = "application/problem+json")
)))]
pub(super) async fn retry_model(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
    body: Result<Json<ModelRetry>, JsonRejection>,
) -> Response {
    match body {
        Ok(Json(change)) => run(id, source, Operation::Retry(change)).await,
        Err(error) => invalid_json(id, error),
    }
}

#[cfg(unix)]
pub(super) fn legacy_snapshot(
    source: SettingsSource,
) -> Result<ModelSnapshot, carrot_protocol::ErrorCode> {
    snapshot(source, Operation::Read)
}

#[cfg(unix)]
fn snapshot(
    source: SettingsSource,
    op: Operation,
) -> Result<ModelSnapshot, carrot_protocol::ErrorCode> {
    use carrot_platform::models::{ModelError, egpu::Block};
    use carrot_protocol::{
        ErrorCode,
        models::{GpuRecovery, GpuStatus, ModelBlock, ModelKind},
    };

    let files = source.models.as_ref().ok_or(ErrorCode::Unavailable)?;
    if !matches!(op, Operation::Read) && !source.write_models {
        return Err(ErrorCode::Unavailable);
    }
    let error = |e| match e {
        ModelError::Invalid => ErrorCode::InvalidRequest,
        ModelError::Conflict => ErrorCode::Conflict,
        ModelError::Read(_) => ErrorCode::Unavailable,
    };
    let library = match op {
        Operation::Select(change) => match change.kind {
            ModelKind::External => files
                .select(false, &change.id, &change.expected)
                .map_err(error)?,
            ModelKind::Internal => {
                source.select_internal_driving(&change.id, &change.expected)?;
                files.library().map_err(|_| ErrorCode::Unavailable)?
            }
            ModelKind::Jetson => {
                files
                    .select_jetson(&change.id, &change.expected)
                    .map_err(error)?;
                files.library().map_err(|_| ErrorCode::Unavailable)?
            }
        },
        Operation::Read => files.library().map_err(|_| ErrorCode::Unavailable)?,
        Operation::Retry(change) => {
            if change.key.len() != 64 || !change.key.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ErrorCode::InvalidRequest);
            }
            files.request_retry(&change.key).map_err(error)?;
            files.library().map_err(|_| ErrorCode::Unavailable)?
        }
    };

    // A missing device signal is unknown. Boot selection alone cannot establish activity.
    let params = source.params().ok();
    let flag = |name| match params.as_ref()?.setting_int(name).ok()? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    // modeld raises both flags before the first output is ready.
    let loading = flag("UsbGpuLoading");
    let active = match (flag("UsbGpuActive"), loading) {
        (Some(false), _) | (_, Some(true)) => Some(false),
        (Some(true), Some(false)) => Some(true),
        _ => None,
    };
    let failed = active != Some(true) && flag("UsbGpuStartupFailed") == Some(true);
    let gpu = files.egpu().ok().map(|status| GpuStatus {
        error: if failed {
            Some(status.runtime_error.unwrap_or("runtime"))
        } else {
            status.error
        }
        .map(str::to_owned),
        retry_seconds: status.retry_seconds,
        block: status.block.map(|block| match block {
            Block::Restart => ModelBlock::Restart,
            Block::Verify => ModelBlock::Verify,
            Block::Unknown => ModelBlock::Unknown,
        }),
        // A finished recovery can outlive its report by a moment.
        recovery: status
            .recovery
            .filter(|_| active != Some(true))
            .map(|recovery| GpuRecovery {
                state: recovery.state.into(),
                reason: recovery.reason.map(str::to_owned),
                attempts: recovery.attempts,
                limit: recovery.limit,
                retry_seconds: recovery.retry_seconds,
            }),
        seen: flag("UsbGpuHardwareSeen"),
        connected: flag("UsbGpuPresent"),
        active,
        loading,
        phase: status.phase,
        model: status.model,
        downloaded_bytes: status.downloaded_bytes,
        total_bytes: status.total_bytes,
        blocked: status.blocked,
        failure_phase: status.failure_phase,
        retry_pending: status.retry_pending,
        retry_key: status
            .retry_key
            .filter(|_| source.write_models && !status.retry_pending),
    });
    let (internal, internal_failed) = internal_group(files, params.as_ref());
    Ok(ModelSnapshot {
        external: group(library.external),
        internal,
        internal_failed,
        jetson_fresh: library.jetson_fresh,
        gpu,
        jetlink: files.jetlink().map(jetlink),
        jetson: jetson_selection(files),
    })
}

/// Our drivingd selects its own model by index in `InternalDrivingModel` and
/// reports what loaded in `InternalDrivingModelStatus`. Installed bundles live
/// in `rust/bin/driving-models-*` next to CD210.
#[cfg(unix)]
fn internal_group(
    files: &carrot_platform::models::ModelFiles,
    params: Option<&carrot_platform::Params>,
) -> (carrot_protocol::models::ModelGroup, bool) {
    use carrot_platform::models::{INTERNAL_DRIVING, InternalDriving};
    use carrot_protocol::models::{ModelChoice, ModelGroup};
    let index = params
        .and_then(|params| params.setting_int("InternalDrivingModel").ok())
        .unwrap_or(0);
    let selected = InternalDriving::selected(index);
    let status = params
        .and_then(|params| params.read_text("InternalDrivingModelStatus", 4096).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let running = status
        .as_ref()
        .and_then(|status| status["running"].as_str())
        .filter(|id| InternalDriving::index_of(id).is_some())
        .map(str::to_owned);
    let failed = status
        .as_ref()
        .and_then(|status| status.get("error"))
        .is_some_and(|error| !error.is_null());
    let options = INTERNAL_DRIVING
        .iter()
        .map(|model| ModelChoice {
            id: model.id.into(),
            name: model.name.into(),
            noo: model.noo,
            jetson_only: false,
            available: files.internal_available(model),
            size: None,
            downloaded: false,
            partial_bytes: 0,
            jetson_bytes: None,
        })
        .collect();
    (
        ModelGroup {
            current: running,
            pending: selected.id.into(),
            options,
        },
        failed,
    )
}

#[cfg(unix)]
fn jetson_selection(
    files: &carrot_platform::models::ModelFiles,
) -> carrot_protocol::models::JetsonSelection {
    use carrot_platform::models::ModelFiles as Files;
    use carrot_protocol::models::{JetsonOption, JetsonSelection};
    JetsonSelection {
        current: files.jetson_current(),
        options: Files::jetson_choices()
            .iter()
            .map(|choice| JetsonOption {
                id: choice.id.into(),
                name: choice.name.into(),
                sha256: choice.sha256.map(str::to_owned),
                trial: choice.trial,
            })
            .collect(),
    }
}

#[cfg(unix)]
fn jetlink(
    link: carrot_platform::models::jetlink::Jetlink,
) -> carrot_protocol::models::JetlinkStatus {
    use carrot_platform::models::jetlink::{Host, Severity};
    use carrot_protocol::models::{JetlinkHost, JetlinkSeverity, JetlinkStatus, JetlinkUpdate};
    let usb_block = link.detail.as_deref().and_then(usb_block);
    JetlinkStatus {
        host: match link.host {
            Host::Jetson => JetlinkHost::Jetson,
            Host::Mac => JetlinkHost::Mac,
            Host::Ios => JetlinkHost::Ios,
            Host::Android => JetlinkHost::Android,
            Host::Other => JetlinkHost::Other,
        },
        state: link.state.into(),
        severity: match link.severity {
            Severity::Ok => JetlinkSeverity::Ok,
            Severity::Warning => JetlinkSeverity::Warning,
            Severity::Error => JetlinkSeverity::Error,
            Severity::Unknown => JetlinkSeverity::Unknown,
        },
        stage: link.stage.map(str::to_owned),
        usb_block,
        detail: link
            .detail
            .map(|text| crate::diagnostics::masked(&text).trim().to_owned())
            .filter(|text| !text.is_empty()),
        update: link.update.map(|update| JetlinkUpdate {
            state: update.state,
            fraction: update.fraction,
        }),
        addresses: link.addresses,
        temperature: link.temperature,
        active: link.active,
        fresh: link.fresh,
    }
}

/// The USB helper prefixes its reason with `[adb-handoff:<code>]`.
#[cfg(unix)]
fn usb_block(text: &str) -> Option<String> {
    let (code, _) = text.split_once("[adb-handoff:")?.1.split_once(']')?;
    (!code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        .then(|| code.to_owned())
}

#[cfg(unix)]
fn group(group: carrot_platform::models::Group) -> carrot_protocol::models::ModelGroup {
    use carrot_protocol::models::{ModelChoice, ModelGroup};
    ModelGroup {
        current: group.current,
        pending: group.pending,
        options: group
            .options
            .into_iter()
            .map(|item| ModelChoice {
                id: item.id,
                name: item.name,
                noo: item.noo,
                jetson_only: item.jetson_only,
                available: item.available,
                size: item.size,
                downloaded: item.downloaded,
                partial_bytes: item.partial_bytes,
                jetson_bytes: item.jetson_bytes,
            })
            .collect(),
    }
}
