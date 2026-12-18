//! Vehicle half of the pinned Jetson boot gate. The host verifies the signed release.
use super::{Client, Transport};
use crate::{Deadline, Error};
use serde_json::Value;
use std::time::{Duration, Instant};

const DEFAULT_HOST: &[u8] = include_bytes!("../../data/host_release.json");
const SPRINGBOK_HOST: &[u8] = include_bytes!("../../data/springbok_host_release.json");

// Only a published K9 release can change the boot pin. The Jetson verifies
// the Ed25519 signature and both release assets before activation.
fn boot_release<'a>(pick: &str, candidate: &'a [u8]) -> Result<&'a [u8], Error> {
    if pick != "springbok-v1" {
        return Ok(DEFAULT_HOST);
    }
    let release: Value = serde_json::from_slice(candidate)?;
    if release.is_null() {
        // No dedicated release published yet. Keep the existing signed gate
        // and the verified Springbok engine request after the runtime HELLO.
        return Ok(DEFAULT_HOST);
    }
    let base: Value = serde_json::from_slice(DEFAULT_HOST)?;
    let spec: Value = serde_json::from_slice(include_bytes!("../../data/springbok_onnx_v1.json"))?;
    let commit = release["source_commit"].as_str().unwrap_or_default();
    let prefix = "https://github.com/2020K9/carrotpilot/releases/download/";
    if release["format"] != 1
        || release["storage_format"] != 1
        || release["runtime"] != base["runtime"]
        || release.get("delivery").is_some()
        || commit.len() != 40
        || !commit.bytes().all(|b| b.is_ascii_hexdigit())
        || release["source_commit"] == base["source_commit"]
        || release["model"]["sha256"] != crate::jetson_pick::SPRINGBOK_SHA
        || release["model"]["size"] != spec["nbytes"]
        || release["model"]["url"] != crate::jetson_pick::SPRINGBOK_K9_URL
        || release["signature"].as_str().is_none_or(str::is_empty)
        || ["bundle", "model"].iter().any(|key| {
            release[*key]["url"]
                .as_str()
                .is_none_or(|url| !url.starts_with(prefix))
        })
    {
        return Err(Error::Contract("invalid K9 Springbok host release"));
    }
    Ok(candidate)
}

impl<T: Transport> Client<T> {
    pub(super) fn boot_update(&mut self, hello: &Value) -> Result<(), Error> {
        if hello["carrot_host"] != "jetson" || hello["carrot_boot_update_v1"] != true {
            return Ok(());
        }
        let mut release = DEFAULT_HOST;
        let mut springbok = false;
        if self.transport.gadget() {
            if let Some(app) = &self.app {
                let pick = crate::jetson_pick::read(&app.cache)?;
                springbok = pick == "springbok-v1";
                release = boot_release(&pick, SPRINGBOK_HOST)?;
            }
        }
        let pin: Value = serde_json::from_slice(release)?;
        if let Ok(mut status) = self.status.lock() {
            status["host_release_sha256"] = pin["model"]["sha256"].clone();
            status["host_source_commit"] = pin["source_commit"].clone();
            status["springbok_pending_release"] = Value::Bool(springbok && release == DEFAULT_HOST);
        }
        while self.app.as_ref().is_some_and(|app| (app.connected)()) {
            let deadline = Deadline::after(Duration::from_secs(2))?;
            self.send(0x4003, release, deadline)?;
            self.provision_wifi(false)?;
            let sequence = self.send(12, b"{}", deadline)?;
            let state: Value =
                serde_json::from_slice(&self.expect_setup(13, sequence, deadline)?.payload)?;
            let update = state
                .get("carrot_update")
                .filter(|value| value.is_object())
                .filter(|value| serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= 16384))
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            self.report("updating", "boot-update", Some(hello), None);
            if let Ok(mut status) = self.status.lock() {
                status["host_update"] = update.clone();
            }
            if update["state"] == "ready" {
                break;
            }
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(500) {
                if self.app.as_ref().is_none_or(|app| !(app.connected)()) {
                    return Err(Error::Closed);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        // A gate cannot serve inference. Require a fresh runtime HELLO even after ready.
        Err(Error::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jetson_pick_boot_keeps_other_models_and_rejects_wrong_identity() {
        for pick in ["default", "n16", "n16-kr-v8", "n16-kr-t6w5"] {
            assert_eq!(boot_release(pick, b"invalid").unwrap(), DEFAULT_HOST);
        }
        assert_eq!(boot_release("springbok-v1", b"null").unwrap(), DEFAULT_HOST);
        assert!(boot_release("springbok-v1", DEFAULT_HOST).is_err());
        assert!(boot_release("springbok-v1", b"{}").is_err());
        let selected = boot_release("springbok-v1", SPRINGBOK_HOST).unwrap();
        let published: Value = serde_json::from_slice(SPRINGBOK_HOST).unwrap();
        if !published.is_null() {
            assert_eq!(selected, SPRINGBOK_HOST);
        }
    }
}
