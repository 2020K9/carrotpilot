//! A separate Orin preference: never sent in an Android/Mac HELLO.
use crate::{model_spec::ModelSpec, Error};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

const FILE: &str = "orin-model";
const DEFAULT_RELEASE: &[u8] = include_bytes!("../data/host_release.json");
const SPRINGBOK_HOST: &[u8] = include_bytes!("../data/springbok_host_release.json");
pub const SPRINGBOK_URL: &str = "https://huggingface.co/commaai/openpilot_driving_models/resolve/64907183bd7315d3f263eed10e0339e611b4e1e0/96459b27-133d-440c-9c50-3eb0f95bcb58/32768/big_driving_supercombo.onnx";
pub(crate) const SPRINGBOK_K9_URL: &str = "https://github.com/2020K9/carrotpilot/releases/download/k9-springbok-833d8f965c5db6dc/big_driving_supercombo.onnx";
pub const SPRINGBOK_SHA: &str = "833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432";
/// openpilot 1.0 Impala (commaai/openpilot #39613, the official ONNX
/// `0468a55e` on Hugging Face): the 7 inputs / 18452 outputs and the
/// output_slices are Springbock 1.0's (non-navigation, stateful). K9 serves
/// it from this fork's GitHub release so a Jetson without HF access can take it.
pub const IMPALA_SHA: &str = "1c0b59d6b9e5a499cf491bdd7020303f30bd2b022a5fba68ca57d42f4cb2627d";
pub const IMPALA_URL: &str =
    "https://github.com/2020K9/carrotpilot/releases/download/k9-impala-1c0b59d6b9e5a499/impala_onnx_v1.onnx";
pub const SCARAB_SHA: &str = "962396e7909556af6a9c7bfb7ad6db01a8d2c8da0760379eb71efda004cb3548";
pub const N16_SHA: &str = "01effc679eb46d6036ce0302673a87fe2dcfcc95a679daeeb929679e53c3647a";
/// Springbock NOO v8 S2b: one stateful navigation graph (11 inputs, 5 states)
/// whose outputs add Parallax's camera features and the NOO add-on networks.
/// Runs on the Jetson as an ordinary v2 navigation model; the comma applies
/// `noo_v8` add-ons and Parallax locally.
pub const SPRINGBOCK_NOO_V8_SHA: &str = "7bd6da6408e755266b1d326aebbdefec6e7415dd5ca923777cda03cb3c9b16e5";
pub const SPRINGBOCK_NOO_V8_URL: &str =
    "https://github.com/2020K9/carrotpilot/releases/download/k9-springbock-s2b-7bd6da6408e75526/springbock_noo_v8_S2b.onnx";
pub const KR_V8_SHA: &str = "82c9330e32bee3909aff9bd34461c51c2b2b4f5434ec06721b2b3b6332a4392e";
pub const KR_V9_SHA: &str = "2cfe2d7873b56a2b7b53b594a9d14fe51afffccdedf6a63dc566c6a25c7f219a";
pub const LS2_NAV_V2_A0_SHA: &str =
    "27760d1f4b506c4003d8e9a3b802b5c7eb755762c723b09056dbf0f9ad4cc9f7";

/// The K9 name for the same ONNX as `KR_V9_SHA` (`n16_kr_t6w5.json` and
/// `n16_kr_v9.json` are byte-identical): kept so a preference saved before
/// the upstream rename to v9 still resolves.
pub const KR_T6W5_SHA: &str = KR_V9_SHA;

/// The K9 release assets on this fork (the same bytes the QNAP share served),
/// so a Jetson without NAS access still downloads the model it was given.
pub const KR_V9_URL: &str =
    "https://github.com/2020K9/carrotpilot/releases/download/n16-kr-v9/2cfe2d7873b56a2b.onnx";
pub const LS2_NAV_V2_A0_URL: &str =
    "https://github.com/2020K9/carrotpilot/releases/download/ls2-nav-v2-a0/27760d1f4b506c40.onnx";

/// The model the comma asks a Jetson Orin for.
#[derive(Clone, Debug)]
pub struct Pick {
    pub model: String,
    pub name: String,
    /// The ONNX download for a Jetson that has not got the model.
    pub url: String,
    pub spec: ModelSpec,
    /// Signed Jetson runtime policy for upstream host-side Parallax / NOO v8.
    pub host_parallax: Option<crate::parallax_wire::Mode>,
}

struct OrinModel {
    key: &'static str,
    sha256: &'static str,
    name: &'static str,
    hud_name: &'static str,
    url: &'static str,
    spec_json: &'static [u8],
    release_json: &'static [u8],
    host_parallax: Option<crate::parallax_wire::Mode>,
}

const MODELS: &[OrinModel] = &[
    OrinModel {
        key: "n16",
        sha256: N16_SHA,
        name: "N16 Nav",
        hud_name: "N16 Nav",
        url: "https://upload.shind0.synology.me/models/comma4-big-nav-n16-96244b1f/big_driving_supercombo.onnx",
        spec_json: include_bytes!("../data/n16.json"),
        release_json: DEFAULT_RELEASE,
        host_parallax: None,
    },
    OrinModel {
        key: "springbock-noo-v8",
        sha256: SPRINGBOCK_NOO_V8_SHA,
        name: "Springbock NOO v8 S2b",
        hud_name: "SB S2b",
        url: SPRINGBOCK_NOO_V8_URL,
        spec_json: include_bytes!("../data/s2b.json"),
        release_json: include_bytes!("../data/noo-release.json"),
        host_parallax: None,
    },
    OrinModel {
        key: "impala",
        sha256: IMPALA_SHA,
        name: "Impala",
        hud_name: "Impala",
        url: IMPALA_URL,
        spec_json: include_bytes!("../data/impala_onnx_v1.json"),
        release_json: DEFAULT_RELEASE,
        host_parallax: None,
    },
    OrinModel {
        key: "n16-kr-v8",
        sha256: KR_V8_SHA,
        name: "N16 KR v8",
        hud_name: "N16 v8",
        // K9: served from this fork's release asset, not the QNAP share.
        url: "https://github.com/2020K9/carrotpilot/releases/download/n16-kr-v8/82c9330e32bee390.onnx",
        spec_json: include_bytes!("../data/n16.json"),
        release_json: DEFAULT_RELEASE,
        host_parallax: None,
    },
    OrinModel {
        key: "n16-kr-v9",
        sha256: KR_V9_SHA,
        name: "N16 KR v9",
        hud_name: "N16 v9",
        url: KR_V9_URL,
        spec_json: include_bytes!("../data/n16_kr_v9.json"),
        release_json: DEFAULT_RELEASE,
        host_parallax: None,
    },
    OrinModel {
        key: "ls2-nav-v2-a0",
        sha256: LS2_NAV_V2_A0_SHA,
        name: "LS2 Nav v2 A0",
        hud_name: "LS2N A0",
        url: LS2_NAV_V2_A0_URL,
        spec_json: include_bytes!("../data/ls2_nav_v2_a0.json"),
        release_json: DEFAULT_RELEASE,
        host_parallax: None,
    },
    OrinModel {
        key: "n16-kr-t6w5",
        sha256: KR_T6W5_SHA,
        name: "N16 KR T6w5 (carrot)",
        hud_name: "N16 T6w5",
        url: KR_V9_URL,
        spec_json: include_bytes!("../data/n16_kr_v9.json"),
        release_json: DEFAULT_RELEASE,
        host_parallax: None,
    },
];

/// The exact stock Springbock-class file: same identity, shapes, sizes,
/// checkpoint and every output slice as the pinned spec.
fn matches_pinned(spec: &ModelSpec, pinned: &[u8]) -> bool {
    let Ok(expected) = ModelSpec::parse(pinned) else {
        return false;
    };
    spec.sha256 == expected.sha256
        && spec.input_shapes == expected.input_shapes
        && spec.output_shapes == expected.output_shapes
        && spec.nbytes == expected.nbytes
        && spec.frame_skip == expected.frame_skip
        && spec.checkpoint == expected.checkpoint
        && spec.output_slices.len() == expected.output_slices.len()
        && expected
            .output_slices
            .keys()
            .all(|k| spec.range(k).ok() == expected.range(k).ok())
}

pub(crate) fn supports_v2(spec: &ModelSpec) -> bool {
    if spec.sha256 == SPRINGBOK_SHA {
        return matches_pinned(spec, include_bytes!("../data/springbok_onnx_v1.json"));
    }
    if spec.sha256 == IMPALA_SHA {
        return matches_pinned(spec, include_bytes!("../data/impala_onnx_v1.json"));
    }
    spec.stateful()
        && MODELS.iter().any(|model| {
            model.sha256 == spec.sha256 && (model.host_parallax.is_some() || spec.navigation())
        })
}

pub fn release_bytes_for_key(key: &str) -> &'static [u8] {
    if key == "springbok-v1" {
        return SPRINGBOK_HOST;
    }
    MODELS
        .iter()
        .find(|model| model.key == key)
        .map_or(DEFAULT_RELEASE, |model| model.release_json)
}

pub fn release_bytes(cache: &Path) -> &'static [u8] {
    read(cache)
        .map(|key| release_bytes_for_key(&key))
        .unwrap_or(DEFAULT_RELEASE)
}

pub fn release_json(cache: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(release_bytes(cache)).ok()
}

pub fn host_parallax_for_cache(cache: &Path) -> Option<crate::parallax_wire::Mode> {
    let key = read(cache).ok()?;
    MODELS
        .iter()
        .find(|model| model.key == key)
        .and_then(|model| model.host_parallax)
}

/// Model cache directory shared by jetlinkd, wifi helper, HUD snapshot and carrot-server.
pub fn default_cache_dir() -> std::path::PathBuf {
    std::env::var_os("JETLINK_MODEL_CACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/data/jetlink"))
}

pub fn model_name(sha256: &str) -> Option<&'static str> {
    MODELS
        .iter()
        .find(|model| model.sha256.eq_ignore_ascii_case(sha256))
        .map(|model| model.name)
}

pub fn hud_name(sha256: &str) -> Option<&'static str> {
    MODELS
        .iter()
        .find(|model| model.sha256.eq_ignore_ascii_case(sha256))
        .map(|model| model.hud_name)
}

pub fn read(cache: &Path) -> std::io::Result<String> {
    match fs::read_to_string(cache.join(FILE)) {
        Ok(value) => {
            let trimmed = value.trim();
            Ok(if trimmed.is_empty() || trimmed == "scarab-v1" {
                "default".into()
            } else {
                trimmed.to_owned()
            })
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok("default".into()),
        Err(e) => Err(e),
    }
}

pub fn save(cache: &Path, key: &str) -> std::io::Result<()> {
    if key != "default"
        && key != "springbok-v1"
        && !MODELS.iter().any(|model| model.key == key)
    {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "unknown Orin model",
        ));
    }
    fs::create_dir_all(cache)?;
    let mut file = tempfile::NamedTempFile::new_in(cache)?;
    file.write_all(key.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(cache.join(FILE))?;
    Ok(())
}

pub fn resolve_key(key: &str) -> Result<Option<Pick>, Error> {
    resolve_key_logged(None, key)
}

/// Resolves a saved Orin preference. An unknown key (for example a model name
/// written by another branch) is only a warning: the link falls back to
/// `default` instead of ending the session with a contract error.
pub fn resolve_key_logged(cache: Option<&Path>, key: &str) -> Result<Option<Pick>, Error> {
    if key == "default" {
        return Ok(None);
    }
    if key == "springbok-v1" {
        return springbok_pick();
    }
    let Some(model) = MODELS.iter().find(|model| model.key == key) else {
        crate::diag::log_dedup(
            cache,
            format!("unknown Orin model preference '{key}'; falling back to default"),
        );
        return Ok(None);
    };
    let mut spec = ModelSpec::parse(model.spec_json)?;
    spec.sha256 = model.sha256.into();
    spec.validate()?;
    Ok(Some(Pick {
        model: model.key.into(),
        name: model.name.into(),
        url: model.url.into(),
        spec,
        host_parallax: model.host_parallax,
    }))
}

pub fn resolve(cache: &Path) -> Result<Option<Pick>, Error> {
    resolve_key_logged(Some(cache), &read(cache)?)
}

/// openpilot 1.0 Springbok: the model URL follows the K9-signed host release so
/// a signed boot bundle and the ONNX it was built for cannot drift apart.
fn springbok_pick() -> Result<Option<Pick>, Error> {
    let release: serde_json::Value = serde_json::from_slice(SPRINGBOK_HOST)?;
    let url = if release.is_null() {
        SPRINGBOK_URL
    } else if release["model"]["sha256"] == SPRINGBOK_SHA
        && release["model"]["url"] == SPRINGBOK_K9_URL
    {
        SPRINGBOK_K9_URL
    } else {
        return Err(Error::Contract("K9 Springbok model release mismatch"));
    };
    let spec = ModelSpec::parse(include_bytes!("../data/springbok_onnx_v1.json"))?;
    Ok(Some(Pick {
        model: "springbok-v1".into(),
        name: "Springbok 1.0".into(),
        url: url.into(),
        spec,
        host_parallax: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{adapter::Adapter, session_contract::SessionContract, wire::Version, Deadline};

    /// The same file as `n16-kr-v9`, so it is not offered twice in `model_name`.
    const LEGACY_KEY: &str = "n16-kr-t6w5";

    #[test]
    fn all_orin_models_validate_and_support_v2_and_noo_aux() {
        let cache = tempfile::tempdir().unwrap();
        assert_eq!(read(cache.path()).unwrap(), "default");
        assert!(resolve(cache.path()).unwrap().is_none());

        for model in MODELS.iter().filter(|model| model.key != LEGACY_KEY) {
            save(cache.path(), model.key).unwrap();
            assert_eq!(read(cache.path()).unwrap(), model.key);
            let pick = resolve(cache.path()).unwrap().unwrap();
            assert_eq!(pick.spec.sha256, model.sha256);
            assert!(pick.url.starts_with("https://"), "{}", model.key);
            assert!(supports_v2(&pick.spec), "{}", model.key);
            assert_eq!(host_parallax_for_cache(cache.path()), model.host_parallax);
            let release: serde_json::Value =
                serde_json::from_slice(release_bytes(cache.path())).unwrap();
            assert!(release["signature"].as_str().is_some_and(|s| !s.is_empty()));
            if let Some(mode) = model.host_parallax {
                assert_eq!(release["model"]["sha256"], model.sha256);
                assert_eq!(pick.spec.packed_count(Version::V2).unwrap(), 12);
                assert_eq!(pick.spec.packed_count(Version::V3).unwrap(), 12);
                let raw = serde_json::to_value(&pick.spec).unwrap();
                let session =
                    SessionContract::parse_with_parallax(raw, Version::V2, Some(mode)).unwrap();
                assert_eq!(session.packed_count(), mode.ipc_packed_floats());
                assert_eq!(session.output_count().unwrap(), crate::parallax_wire::REPLY);
                let mut adapter = Adapter::for_session(&session).unwrap();
                let output = vec![0.01f32; crate::parallax_wire::REPLY];
                let pred = adapter
                    .parse(
                        &output,
                        Deadline::after(std::time::Duration::from_secs(1)).unwrap(),
                    )
                    .unwrap();
                assert!(pred.noo_aux.is_none());
            } else {
                // Impala is the Springbock 1.0 class (non-navigation stateful):
                // 12 scalars only, 18452 outputs.
                let packed = if model.key == "impala" {
                    12
                } else {
                    12 + crate::model_spec::NAVIGATION_FLOATS
                };
                assert_eq!(pick.spec.packed_count(Version::V2).unwrap(), packed, "{}", model.key);
                assert_eq!(pick.spec.packed_count(Version::V3).unwrap(), packed, "{}", model.key);
                let mut adapter = Adapter::for_spec(&pick.spec).unwrap();
                let output = vec![0.01f32; pick.spec.output_count().unwrap()];
                let pred = adapter
                    .parse(
                        &output,
                        Deadline::after(std::time::Duration::from_secs(1)).unwrap(),
                    )
                    .unwrap();
                let expect_noo = matches!(model.key, "n16-kr-v9" | "ls2-nav-v2-a0");
                assert_eq!(pred.noo_aux.is_some(), expect_noo, "{}", model.key);
            }
            assert_eq!(model_name(model.sha256), Some(model.name));
            assert_eq!(hud_name(model.sha256), Some(model.hud_name));
        }
        assert_eq!(release_bytes(cache.path()), DEFAULT_RELEASE);

        assert!(save(cache.path(), "unknown-model").is_err());
    }

    #[test]
    fn unknown_model_preference_falls_back_to_default_with_warning() {
        let cache = tempfile::tempdir().unwrap();
        // A key no branch ships; the dedup log window is process-wide, so this
        // test keeps its own text apart from the client-level fallback test.
        std::fs::write(cache.path().join(FILE), "n16-kr-vx").unwrap();
        assert_eq!(read(cache.path()).unwrap(), "n16-kr-vx");
        assert!(resolve(cache.path()).unwrap().is_none());
        let log_text =
            std::fs::read_to_string(cache.path().join(crate::diag::LOG_FILE)).unwrap();
        assert!(
            log_text.contains("unknown Orin model preference 'n16-kr-vx'"),
            "{log_text}"
        );
        assert!(log_text.contains("falling back to default"), "{log_text}");
    }

    #[test]
    fn retired_orin_scarab_selection_returns_to_default() {
        let cache = tempfile::tempdir().unwrap();
        fs::write(cache.path().join(FILE), "scarab-v1").unwrap();
        assert_eq!(read(cache.path()).unwrap(), "default");
        assert!(resolve(cache.path()).unwrap().is_none());
        assert!(save(cache.path(), "scarab-v1").is_err());
    }

    #[test]
    fn t6w5_preserves_the_aux_output_and_v8_rollback() {
        let cache = tempfile::tempdir().unwrap();
        save(cache.path(), "n16-kr-t6w5").unwrap();
        let pick = resolve(cache.path()).unwrap().unwrap();
        assert_eq!(pick.spec.sha256, KR_T6W5_SHA);
        assert_eq!(pick.spec.nbytes, 817_151_022);
        assert_eq!(pick.spec.output_count().unwrap(), 18_597);
        assert_eq!(pick.spec.range("noo_aux").unwrap(), [18_580, 18_597]);
        assert!(supports_v2(&pick.spec));
        save(cache.path(), "n16-kr-v8").unwrap();
        let v8 = resolve(cache.path()).unwrap().unwrap().spec;
        assert_eq!(v8.input_shapes.len(), 11);
        assert_eq!(pick.spec.input_shapes, v8.input_shapes);
        assert_eq!(v8.output_count().unwrap(), 18_580);
        for name in v8.output_slices.keys() {
            assert_eq!(pick.spec.range(name).unwrap(), v8.range(name).unwrap());
        }
    }

    #[test]
    fn kr_v8_resolves_to_its_github_release_asset() {
        let cache = tempfile::tempdir().unwrap();
        save(cache.path(), "n16-kr-v8").unwrap();
        let pick = resolve(cache.path()).unwrap().unwrap();
        assert_eq!(pick.model, "n16-kr-v8");
        assert_eq!(pick.name, "N16 KR v8");
        assert_eq!(
            pick.url,
            "https://github.com/2020K9/carrotpilot/releases/download/n16-kr-v8/82c9330e32bee390.onnx"
        );
        assert_eq!(pick.spec.sha256, KR_V8_SHA);
        assert!(supports_v2(&pick.spec));
    }

    /// The NAS share is not reachable from every Jetson, so each K9 model is
    /// served from this fork's release asset, tagged with its own sha256 prefix.
    #[test]
    fn impala_is_the_stock_springbock_class_stateful_graph() {
        let cache = tempfile::tempdir().unwrap();
        save(cache.path(), "impala").unwrap();
        let pick = resolve(cache.path()).unwrap().unwrap();
        assert_eq!(pick.model, "impala");
        assert_eq!(pick.name, "Impala");
        assert_eq!(hud_name(IMPALA_SHA), Some("Impala"));
        assert_eq!(model_name(IMPALA_SHA), Some("Impala"));
        assert_eq!(pick.url, IMPALA_URL);
        assert_eq!(pick.spec.sha256, IMPALA_SHA);
        assert_eq!(pick.spec.nbytes, 764_143_646);
        assert_eq!(pick.spec.output_count().unwrap(), 18_452);
        assert_eq!(pick.spec.input_shapes.len(), 7);
        assert!(!pick.spec.navigation());
        assert!(pick.spec.stateful());
        assert!(supports_v2(&pick.spec));
        assert!(pick.url.starts_with("https://github.com/2020K9/carrotpilot/releases/download/"));
        // A spec with another slice is not this exact stock file.
        let mut altered = pick.spec.clone();
        altered.output_slices.insert("pad".into(), vec![Some(18450), Some(18451)]);
        assert!(!matches_pinned(&altered, include_bytes!("../data/impala_onnx_v1.json")));
    }

    #[test]
    fn k9_picks_download_from_their_github_release_assets() {
        let cache = tempfile::tempdir().unwrap();
        for (key, url, sha) in [
            ("n16-kr-v9", KR_V9_URL, KR_V9_SHA),
            ("n16-kr-t6w5", KR_V9_URL, KR_T6W5_SHA),
            ("ls2-nav-v2-a0", LS2_NAV_V2_A0_URL, LS2_NAV_V2_A0_SHA),
        ] {
            save(cache.path(), key).unwrap();
            let pick = resolve(cache.path()).unwrap().unwrap();
            assert_eq!(pick.url, url, "{key}");
            assert_eq!(pick.spec.sha256, sha, "{key}");
            assert!(pick.url.starts_with("https://github.com/2020K9/carrotpilot/releases/download/"));
            assert!(pick.url.contains(&pick.spec.sha256[..16]), "{key}");
            assert!(!pick.url.contains("lunabox"), "{key}");
        }
    }
}
