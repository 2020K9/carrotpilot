//! A separate Orin preference: never sent in an Android/Mac HELLO.
use crate::{app_pick::AppPick, model_spec::ModelSpec, Error};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

const FILE: &str = "orin-model";
pub const SPRINGBOK_URL: &str = "https://huggingface.co/commaai/openpilot_driving_models/resolve/64907183bd7315d3f263eed10e0339e611b4e1e0/96459b27-133d-440c-9c50-3eb0f95bcb58/32768/big_driving_supercombo.onnx";
pub(crate) const SPRINGBOK_K9_URL: &str = "https://github.com/2020K9/carrotpilot/releases/download/k9-springbok-833d8f965c5db6dc/big_driving_supercombo.onnx";
pub const SPRINGBOK_SHA: &str = "833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432";
pub const SCARAB_SHA: &str = "962396e7909556af6a9c7bfb7ad6db01a8d2c8da0760379eb71efda004cb3548";
pub const N16_SHA: &str = "01effc679eb46d6036ce0302673a87fe2dcfcc95a679daeeb929679e53c3647a";
pub const KR_V8_SHA: &str = "82c9330e32bee3909aff9bd34461c51c2b2b4f5434ec06721b2b3b6332a4392e";

pub const KR_T6W5_SHA: &str = "2cfe2d7873b56a2b7b53b594a9d14fe51afffccdedf6a63dc566c6a25c7f219a";

pub(crate) fn supports_v2(spec: &ModelSpec) -> bool {
    if spec.sha256 == SPRINGBOK_SHA {
        let Ok(expected) = ModelSpec::parse(include_bytes!("../data/springbok_onnx_v1.json")) else {
            return false;
        };
        return spec.sha256 == expected.sha256
            && spec.input_shapes == expected.input_shapes
            && spec.output_shapes == expected.output_shapes
            && spec.nbytes == expected.nbytes
            && spec.frame_skip == expected.frame_skip
            && spec.checkpoint == expected.checkpoint
            && spec.output_slices.len() == expected.output_slices.len()
            && expected.output_slices.keys().all(|k| spec.range(k).ok() == expected.range(k).ok());
    }
    spec.stateful()
        && spec.navigation()
        && matches!(spec.sha256.as_str(), N16_SHA | KR_V8_SHA | KR_T6W5_SHA)
}

pub fn read(cache: &Path) -> std::io::Result<String> {
    match fs::read_to_string(cache.join(FILE)) {
        // Old web versions could leave the now internal-only pick on disk.
        Ok(value) if value.trim() == "scarab-v1" => Ok("default".into()),
        Ok(value) => Ok(value),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok("default".into()),
        Err(e) => Err(e),
    }
}

pub fn save(cache: &Path, key: &str) -> std::io::Result<()> {
    if !matches!(key, "default" | "springbok-v1" | "n16" | "n16-kr-v8" | "n16-kr-t6w5") {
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

pub fn resolve(cache: &Path) -> Result<Option<AppPick>, Error> {
    let key = read(cache)?;
    let (name, url) = match key.as_str() {
        "default" => return Ok(None),
        "springbok-v1" => {
            let release: serde_json::Value =
                serde_json::from_slice(include_bytes!("../data/springbok_host_release.json"))?;
            let url = if release.is_null() {
                SPRINGBOK_URL
            } else if release["model"]["sha256"] == SPRINGBOK_SHA
                && release["model"]["url"] == SPRINGBOK_K9_URL
            {
                SPRINGBOK_K9_URL
            } else {
                return Err(Error::Contract("K9 Springbok model release mismatch"));
            };
            ("Springbok 1.0", url)
        }
        "n16" => ("N16 Nav", "https://upload.shind0.synology.me/models/comma4-big-nav-n16-96244b1f/big_driving_supercombo.onnx"),
        "n16-kr-v8" => ("N16 KR v8", "https://github.com/2020K9/carrotpilot/releases/download/n16-kr-v8/82c9330e32bee390.onnx"),
        "n16-kr-t6w5" => ("N16 KR T6w5 (carrot)", "https://lunabox.myqnapcloud.com/share.cgi?ssid=a23dac96ecbe45f5b3a3d7dbb420dd3f&fid=a23dac96ecbe45f5b3a3d7dbb420dd3f&open=normal&ep="),
        _ => return Err(Error::Contract("unknown Orin model preference")),
    };
    let mut spec = if key == "springbok-v1" {
        ModelSpec::parse(include_bytes!("../data/springbok_onnx_v1.json"))?
    } else if key == "n16-kr-t6w5" {
        ModelSpec::parse(include_bytes!("../data/n16_kr_t6w5.json"))?
    } else {
        ModelSpec::parse(include_bytes!("../data/n16.json"))?
    };
    if key == "n16-kr-v8" {
        spec.sha256 = KR_V8_SHA.into();
    }
    Ok(Some(AppPick {
        model: key,
        name: name.into(),
        url: url.into(),
        at: 1.,
        spec,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
