//! Legacy Carrot Web URLs that older clients still call. They share the v1 handlers.
use super::{Access, Policy, RequestId, SettingsSource};
use axum::{
    Extension, Json, Router,
    extract::{RawQuery, rejection::JsonRejection},
    http::StatusCode,
    response::{Redirect, Response},
    routing::{delete, get, patch, post},
};
use carrot_protocol::destination::{Destination, DestinationSearch};

pub(super) const LEGACY_EGPU_MODEL: &str = "/api/egpu/model";
pub(super) const LEGACY_DESTINATION: &str = "/api/navigation/destination";
pub(super) const LEGACY_SEARCH: &str = "/api/navigation/search";
pub(super) const LEGACY_MAP: &str = "/api/navigation/map.png";
pub(super) const LEGACY_NAVI: &str = "/navi";

pub(super) fn legacy_routes(access: &Access) -> Router {
    Router::new()
        .route(LEGACY_NAVI, get(navi_page))
        // Carrot Vision 3D (com.carrotvision3d.cv4) loads the decoder script
        // and opens the compact-state socket. The Android app's WebView origin
        // and cross-site script fetch never satisfy the browser policy, so
        // these stay open like the legacy web's realtime routes.
        .route(super::compact::VISION_COMPACT_JS, get(super::compact::vision_compact_js))
        .route(super::compact::COMPACT_STATE, get(super::compact::compact_state))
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
            access.guard(Policy::Maintenance, post(legacy_save_destination)),
        )
        .route(
            LEGACY_DESTINATION,
            access.guard(Policy::Maintenance, delete(legacy_clear_destination)),
        )
        .route(
            LEGACY_SEARCH,
            access.guard(Policy::Maintenance, get(legacy_search)),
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

/// Legacy search was `GET /api/navigation/search?q=<text>` (the legacy page
/// `navigation_map.js` still calls it this way). The v1 route takes the same
/// query in a JSON body, so map the parameter onto it.
async fn legacy_search(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
    RawQuery(raw): RawQuery,
) -> Response {
    let Some(query) = raw.as_deref().and_then(|raw| query_param(raw, "q")) else {
        return invalid_request(id);
    };
    super::search_destination(
        Extension(id),
        Extension(source),
        Ok(Json(DestinationSearch { query })),
    )
    .await
}

/// Legacy save posted the place itself (`{latitude, longitude, place_name}`,
/// sometimes with the search result's extra keys) and no `expected` revision.
async fn legacy_save_destination(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
    body: Result<Json<serde_json::Value>, JsonRejection>,
) -> Response {
    let Ok(Json(value)) = body else {
        return invalid_request(id);
    };
    let Some(place) = legacy_place(&value) else {
        return invalid_request(id);
    };
    #[cfg(unix)]
    return super::settings::execute(id, move || source.legacy_destination(Some(place))).await;
    #[cfg(not(unix))]
    {
        let _ = (source, place);
        super::failure(
            id,
            StatusCode::SERVICE_UNAVAILABLE,
            carrot_protocol::ErrorCode::Unavailable,
        )
    }
}

/// Legacy clear was a bare `DELETE /api/navigation/destination`.
async fn legacy_clear_destination(
    Extension(id): Extension<RequestId>,
    Extension(source): Extension<SettingsSource>,
) -> Response {
    #[cfg(unix)]
    return super::settings::execute(id, move || source.legacy_destination(None)).await;
    #[cfg(not(unix))]
    {
        let _ = source;
        super::failure(
            id,
            StatusCode::SERVICE_UNAVAILABLE,
            carrot_protocol::ErrorCode::Unavailable,
        )
    }
}

fn invalid_request(id: RequestId) -> Response {
    super::failure(id, StatusCode::BAD_REQUEST, carrot_protocol::ErrorCode::InvalidRequest)
}

/// The legacy body's coordinates and name, ignoring search-result extras.
fn legacy_place(value: &serde_json::Value) -> Option<Destination> {
    let place = value.as_object()?;
    let latitude = place.get("latitude")?.as_f64()?;
    let longitude = place.get("longitude")?.as_f64()?;
    if !latitude.is_finite() || !longitude.is_finite() {
        return None;
    }
    let place_name = place
        .get("place_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Destination")
        .chars()
        .take(256)
        .collect();
    Some(Destination {
        latitude,
        longitude,
        place_name,
    })
}

pub(super) fn query_param(raw: &str, name: &str) -> Option<String> {
    for pair in raw.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(key)? != name {
            continue;
        }
        return percent_decode(value);
    }
    None
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hex = value.get(index + 1..index + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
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

    #[test]
    fn search_query_is_decoded_from_the_legacy_query_string() {
        assert_eq!(query_param("q=Seoul", "q").as_deref(), Some("Seoul"));
        assert_eq!(
            query_param("q=%EA%B0%95%EB%82%A8+%EC%97%AD&x=1", "q").as_deref(),
            Some("강남 역")
        );
        assert_eq!(query_param("x=1&q=a%2Bb", "q").as_deref(), Some("a+b"));
        assert_eq!(query_param("x=1", "q"), None);
        assert_eq!(query_param("q=%Ea", "q"), None);
        assert_eq!(query_param("", "q"), None);
    }

    #[test]
    fn legacy_place_accepts_bare_and_search_result_bodies() {
        let place = legacy_place(&serde_json::json!({
            "latitude": 37.5, "longitude": 127.0, "place_name": "서울"
        }))
        .unwrap();
        assert_eq!(place.latitude, 37.5);
        assert_eq!(place.longitude, 127.0);
        assert_eq!(place.place_name, "서울");

        // A search result mapped onto the legacy body carries extra keys.
        let place = legacy_place(&serde_json::json!({
            "latitude": 37.5, "longitude": 127.0, "place_name": "서울",
            "name": "서울역", "address": "중구", "distance_m": 12.0
        }))
        .unwrap();
        assert_eq!(place.place_name, "서울");

        let place = legacy_place(&serde_json::json!({"latitude": 1, "longitude": 2})).unwrap();
        assert_eq!(place.place_name, "Destination");
        assert!(legacy_place(&serde_json::json!({"latitude": "37", "longitude": 127})).is_none());
        assert!(legacy_place(&serde_json::json!({"place_name": "x"})).is_none());
        assert!(legacy_place(&serde_json::json!([1, 2])).is_none());
    }
}
