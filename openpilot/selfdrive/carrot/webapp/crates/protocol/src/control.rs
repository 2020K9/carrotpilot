//! Controller selection: rust controller or Kova, its switches and learned state.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ControlModeStatus {
    /// 1 = rust controller (default), 2 = Kova.
    pub mode: i64,
    /// Kova switches keyed by their Params names. Missing means on.
    pub kova: BTreeMap<String, bool>,
    /// Whether a learned low-speed centring correction is stored.
    pub learned: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ControlModePatch {
    pub mode: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct KovaSwitchPatch {
    pub name: String,
    pub enabled: bool,
}
