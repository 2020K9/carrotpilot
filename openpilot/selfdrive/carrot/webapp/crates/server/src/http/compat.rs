//! Legacy Carrot Web URLs that older clients still call. They share the v1 handlers.
use super::{Access, Policy, RequestId, SettingsSource};
use axum::{
    Extension, Router,
    response::{Redirect, Response},
    routing::{get, patch, post},
};

pub(super) const LEGACY_EGPU_MODEL: &str = "/api/egpu/model";
pub(super) const LEGACY_DESTINATION: &str = "/api/navigation/destination";
pub(super) const LEGACY_SEARCH: &str = "/api/navigation/search";
pub(super) const LEGACY_MAP: &str = "/api/navigation/map.png";
pub(super) const LEGACY_NAVI: &str = "/navi";

pub(super) fn legacy_routes(access: &Access) -> Router {
    Router::new()
        .route(LEGACY_NAVI, get(navi_page))
        .route(
            LEGACY_EGPU_MODEL,
            access.guard(Policy::Read, get(egpu_model)),
        )
        .route(
            LEGACY_DESTINATION,
            access.guard(Policy::Read, get(super::read_destination)),
        )
        .route(
            LEGACY_DESTINATION,
            access.guard(Policy::Maintenance, patch(super::save_destination)),
        )
        .route(
            LEGACY_DESTINATION,
            access.guard(Policy::Maintenance, post(super::save_destination)),
        )
        .route(
            LEGACY_SEARCH,
            access.guard(Policy::Maintenance, post(super::search_destination)),
        )
        .route(
            LEGACY_MAP,
            access.guard(Policy::Read, get(super::navigation_preview)),
        )
}

async fn navi_page() -> Redirect {
    Redirect::temporary("/navigation")
}

async fn egpu_model(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
) -> Response {
    #[cfg(unix)]
    return super::settings::execute(id, move || legacy_egpu(source)).await;
    #[cfg(not(unix))]
    {
        let _ = source;
        super::failure(
            id,
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            carrot_protocol::ErrorCode::Unavailable,
        )
    }
}

#[cfg(unix)]
fn legacy_egpu(source: SettingsSource) -> Result<serde_json::Value, carrot_protocol::ErrorCode> {
    let snapshot = super::models::legacy_snapshot(source)?;
    let gpu = snapshot.gpu.as_ref();
    let state = match gpu.and_then(|gpu| gpu.phase.clone()) {
        Some(phase) => phase,
        None if gpu.is_some() => "ready".to_owned(),
        None => "checking".to_owned(),
    };
    let available = gpu.is_some() || snapshot.jetlink.is_some();
    let model_id = gpu.and_then(|gpu| gpu.model.clone());
    let downloaded = gpu.and_then(|gpu| gpu.downloaded_bytes);
    let total = gpu.and_then(|gpu| gpu.total_bytes);
    let error = gpu.and_then(|gpu| gpu.error.clone());
    Ok(serde_json::json!({
        "ok": true,
        "available": available,
        "state": state,
        "model_id": model_id,
        "downloaded_bytes": downloaded,
        "total_bytes": total,
        "error_code": error,
        "jetlink": snapshot.jetlink,
        "gpu": snapshot.gpu,
        "external": snapshot.external,
        "internal": snapshot.internal,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_paths_are_kept() {
        assert_eq!(LEGACY_EGPU_MODEL, "/api/egpu/model");
        assert_eq!(LEGACY_DESTINATION, "/api/navigation/destination");
        assert_eq!(LEGACY_SEARCH, "/api/navigation/search");
        assert_eq!(LEGACY_MAP, "/api/navigation/map.png");
        assert_eq!(LEGACY_NAVI, "/navi");
    }
}
