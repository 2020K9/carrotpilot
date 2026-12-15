//! A separate Orin preference: never sent in an Android/Mac HELLO.
use crate::{app_pick::AppPick, model_spec::ModelSpec, Error};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

const FILE: &str = "orin-model";
pub const N16_SHA: &str = "01effc679eb46d6036ce0302673a87fe2dcfcc95a679daeeb929679e53c3647a";
pub const KR_V8_SHA: &str = "82c9330e32bee3909aff9bd34461c51c2b2b4f5434ec06721b2b3b6332a4392e";

pub const KR_T6W5_SHA: &str = "2cfe2d7873b56a2b7b53b594a9d14fe51afffccdedf6a63dc566c6a25c7f219a";

pub(crate) fn supports_v2(spec: &ModelSpec) -> bool {
    spec.stateful()
        && spec.navigation()
        && matches!(spec.sha256.as_str(), N16_SHA | KR_V8_SHA | KR_T6W5_SHA)
}

pub fn read(cache: &Path) -> std::io::Result<String> {
    match fs::read_to_string(cache.join(FILE)) {
        Ok(value) => Ok(value),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok("default".into()),
        Err(e) => Err(e),
    }
}

pub fn save(cache: &Path, key: &str) -> std::io::Result<()> {
    if !matches!(key, "default" | "n16" | "n16-kr-v8" | "n16-kr-t6w5") {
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
        "n16" => ("N16 Nav", "https://upload.shind0.synology.me/models/comma4-big-nav-n16-96244b1f/big_driving_supercombo.onnx"),
        "n16-kr-v8" => ("N16 KR v8", "https://github.com/2020K9/carrotpilot/releases/download/n16-kr-v8/82c9330e32bee390.onnx"),
        "n16-kr-t6w5" => ("N16 KR T6w5 (carrot)", "https://lunabox.myqnapcloud.com/share.cgi?ssid=a23dac96ecbe45f5b3a3d7dbb420dd3f&fid=a23dac96ecbe45f5b3a3d7dbb420dd3f&open=normal&ep="),
        _ => return Err(Error::Contract("unknown Orin model preference")),
    };
    let mut spec = if key == "n16-kr-t6w5" {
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
