//! The Jetson (Orin) model preference that jetlinkd reads.
//!
//! Same file, keys and hashes as `openpilot_jetlink::jetson_pick`: the comma
//! only stores the choice; jetlinkd offers it to a Jetson while parked.
use super::{ModelError, ModelFiles};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

const FILE: &str = "orin-model";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JetsonChoice {
    pub id: &'static str,
    pub name: &'static str,
    pub sha256: Option<&'static str>,
    pub trial: bool,
}

/// The same list the legacy Carrot Web's `ORIN_CHOICES` shows, in the same
/// order. `default` lets jetlinkd use the connected host's own default.
pub const JETSON_CHOICES: &[JetsonChoice] = &[
    JetsonChoice { id: "default", name: "기존 연결", sha256: None, trial: false },
    JetsonChoice {
        id: "springbok-v1",
        name: "Springbok 1.0 (테스트용)",
        sha256: Some("833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432"),
        trial: true,
    },
    JetsonChoice {
        id: "n16",
        name: "N16 Nav",
        sha256: Some("01effc679eb46d6036ce0302673a87fe2dcfcc95a679daeeb929679e53c3647a"),
        trial: false,
    },
    JetsonChoice {
        id: "springbock-noo-v8",
        name: "Springbock NOO v8 S2b",
        sha256: Some("7bd6da6408e755266b1d326aebbdefec6e7415dd5ca923777cda03cb3c9b16e5"),
        trial: false,
    },
    JetsonChoice {
        id: "impala",
        name: "Impala",
        sha256: Some("1c0b59d6b9e5a499cf491bdd7020303f30bd2b022a5fba68ca57d42f4cb2627d"),
        trial: false,
    },
    JetsonChoice {
        id: "n16-kr-v8",
        name: "N16 KR v8",
        sha256: Some("82c9330e32bee3909aff9bd34461c51c2b2b4f5434ec06721b2b3b6332a4392e"),
        trial: true,
    },
    JetsonChoice {
        id: "n16-kr-v9",
        name: "N16 KR v9",
        sha256: Some("2cfe2d7873b56a2b7b53b594a9d14fe51afffccdedf6a63dc566c6a25c7f219a"),
        trial: true,
    },
    JetsonChoice {
        id: "ls2-nav-v2-a0",
        name: "LS2 Nav v2 A0",
        sha256: Some("27760d1f4b506c4003d8e9a3b802b5c7eb755762c723b09056dbf0f9ad4cc9f7"),
        trial: true,
    },
];

fn known(key: &str) -> bool {
    // `n16-kr-t6w5` is the legacy carrot name for the same ONNX as n16-kr-v9.
    key == "n16-kr-t6w5" || JETSON_CHOICES.iter().any(|choice| choice.id == key)
}

/// Read the saved preference. Missing, blank and the retired `scarab-v1`
/// key mean the default; an unreadable file is reported as default so the
/// page can still show the other groups.
pub fn read(cache: &Path) -> String {
    match fs::read_to_string(cache.join(FILE)) {
        Ok(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() || trimmed == "scarab-v1" {
                "default".into()
            } else {
                trimmed.to_owned()
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => "default".into(),
        Err(_) => "default".into(),
    }
}

/// Save a known choice atomically. A readback must return the exact key.
pub fn save(cache: &Path, key: &str) -> Result<(), ModelError> {
    if !known(key) {
        return Err(ModelError::Invalid);
    }
    fs::create_dir_all(cache).map_err(|_| ModelError::Read(crate::ReadError::Io))?;
    let suffix = getrandom::u64().map_err(|_| ModelError::Read(crate::ReadError::Io))?;
    let temporary = cache.join(format!(".orin-model.{:016x}", suffix));
    let write = || -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(key.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, cache.join(FILE))
    };
    if write().is_err() {
        let _ = fs::remove_file(&temporary);
        return Err(ModelError::Read(crate::ReadError::Io));
    }
    if read(cache) != key {
        return Err(ModelError::Conflict);
    }
    Ok(())
}

impl ModelFiles {
    pub fn jetson_current(&self) -> String {
        read(&self.jetlink_cache())
    }

    pub fn jetson_choices() -> &'static [JetsonChoice] {
        JETSON_CHOICES
    }

    /// Save after confirming the displayed value has not changed since it was read.
    pub fn select_jetson(&self, id: &str, expected: &str) -> Result<String, ModelError> {
        if !known(id) {
            return Err(ModelError::Invalid);
        }
        if self.jetson_current() != expected {
            return Err(ModelError::Conflict);
        }
        save(&self.jetlink_cache(), id)?;
        Ok(id.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("carrot-jetson-{:016x}", getrandom::u64().unwrap()))
    }

    #[test]
    fn missing_blank_and_legacy_values_mean_default() {
        let root = temp();
        assert_eq!(read(&root), "default");
        fs::create_dir_all(&root).unwrap();
        for value in ["", "  ", "scarab-v1"] {
            fs::write(root.join(FILE), value).unwrap();
            assert_eq!(read(&root), "default");
        }
        fs::write(root.join(FILE), "impala\n").unwrap();
        assert_eq!(read(&root), "impala");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_known_keys_are_saved_and_compare_against_the_current_value() {
        let root = temp();
        let files = ModelFiles::new(&root, &root.join("models"), &root.join("catalog"))
            .with_repository(&root);
        assert_eq!(files.jetson_current(), "default");
        assert!(matches!(files.select_jetson("unknown", "default"), Err(ModelError::Invalid)));
        assert!(matches!(files.select_jetson("impala", "n16"), Err(ModelError::Conflict)));
        assert_eq!(files.select_jetson("springbock-noo-v8", "default").unwrap(), "springbock-noo-v8");
        assert_eq!(fs::read_to_string(root.join("data/jetlink").join(FILE)).unwrap(), "springbock-noo-v8");
        assert_eq!(files.jetson_current(), "springbock-noo-v8");
        assert!(matches!(files.select_jetson("unknown", "springbock-noo-v8"), Err(ModelError::Invalid)));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn every_choice_matches_the_jetson_pick_hashes() {
        for choice in JETSON_CHOICES {
            if let Some(sha) = choice.sha256 {
                assert_eq!(sha.len(), 64, "{}", choice.id);
                assert!(sha.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
            }
        }
        assert_eq!(JETSON_CHOICES[0].id, "default");
    }
}
