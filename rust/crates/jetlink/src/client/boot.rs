//! Vehicle half of the pinned Jetson boot gate. The host verifies the signed release.
use super::{Client, Transport};
use crate::{Deadline, Error};
use serde_json::Value;
use std::time::{Duration, Instant};

const DEFAULT_HOST: &[u8] = include_bytes!("../../data/host_release.json");
const SPRINGBOK_HOST: &[u8] = include_bytes!("../../data/springbok_host_release.json");

// Scheduling hint only. The boot gate still verifies the full signed manifest
// and the runtime still has to provide the requested model. Unknown, changed,
// USB-only and development pins retain the initial Wi-Fi wait.
fn same_signed_release(hello: &Value, release: &[u8]) -> bool {
    if hello["carrot_host"] != "jetson" {
        return false;
    }
    let key = if hello["carrot_boot_update_v1"] == true {
        "usb_source_commit"
    } else {
        "carrot_source_commit"
    };
    let Some(commit) = hello[key].as_str().filter(|commit| commit.len() == 40) else {
        return false;
    };
    let Ok(pin) = serde_json::from_slice::<Value>(release) else {
        return false;
    };
    pin.get("delivery").is_none()
        && pin["signature"]
            .as_str()
            .is_some_and(|signature| !signature.is_empty())
        && pin["source_commit"].as_str() == Some(commit)
}

// Only a published K9 release can change the boot pin. The Jetson verifies
// the Ed25519 signature and both release assets before activation.
// 2026-12-28 (준이님 "모든 모델이 동일하게 나오게 해야지"): the Springbok model
// pin now shares the SAME host bundle and source_commit as host_release.json -
// the host bundle carries every model spec in its
// model_catalog (springbock.json) and the manifest model field selects the
// ONNX. So the Springbok source_commit may equal the default host pin.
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
    /// True when the 4 s initial Wi-Fi profile wait is redundant: the Jetson
    /// already reports the signed release this comma pins for it. No network is
    /// needed to confirm that pin; provisioning keeps running in the worker and
    /// is pumped during normal operation.
    pub(super) fn wifi_initial_wait(&self, hello: &Value) -> bool {
        let mut release = DEFAULT_HOST;
        if self.transport.gadget() {
            if let Some(app) = &self.app {
                match crate::jetson_pick::read(&app.cache) {
                    Ok(pick) if pick == "springbok-v1" => {
                        let Ok(selected) = boot_release(&pick, SPRINGBOK_HOST) else {
                            return true;
                        };
                        release = selected;
                    }
                    Ok(pick) => {
                        release = crate::jetson_pick::release_bytes_for_key(&pick);
                    }
                    Err(_) => return true,
                }
            }
        }
        !same_signed_release(hello, release)
    }
    pub(super) fn boot_update(&mut self, hello: &Value) -> Result<(), Error> {
        if hello["carrot_host"] != "jetson" || hello["carrot_boot_update_v1"] != true {
            return Ok(());
        }
        let mut release = DEFAULT_HOST;
        let mut springbok = false;
        if let Some(app) = &self.app {
            let pick = crate::jetson_pick::read(&app.cache)?;
            if pick == "springbok-v1" {
                springbok = true;
                release = boot_release(&pick, SPRINGBOK_HOST)?;
            } else {
                release = crate::jetson_pick::release_bytes_for_key(&pick);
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
                .cloned();
            // No carrot_update object: the gate is gone and the runtime server
            // already owns the USB link. Close now so the caller reconnects with
            // a fresh HELLO instead of waiting here forever.
            let Some(update) = update else {
                return Err(Error::Closed);
            };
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
    use crate::owner::Backend;

    #[test]
    fn wifi_wait_hint_only_for_existing_signed_jetson() {
        let commit = "d".repeat(40);
        let signed = |extra: Value| {
            let mut pin = serde_json::json!({"source_commit": commit.clone(), "signature": "example"});
            if let (Some(pin), Some(extra)) = (pin.as_object_mut(), extra.as_object()) {
                pin.extend(extra.clone());
            }
            serde_json::to_vec(&pin).unwrap()
        };
        let release = signed(serde_json::json!({}));
        for gate in [true, false] {
            let field = if gate {
                "usb_source_commit"
            } else {
                "carrot_source_commit"
            };
            let mut hello = serde_json::json!({
                "carrot_host": "jetson",
                "carrot_boot_update_v1": gate,
            });
            hello[field] = serde_json::json!(commit);
            assert!(same_signed_release(&hello, &release));
            let mut mac = hello.clone();
            mac["carrot_host"] = serde_json::json!("mac");
            assert!(!same_signed_release(&mac, &release));
            let mut other = hello.clone();
            other[field] = serde_json::json!("a".repeat(40));
            assert!(!same_signed_release(&other, &release));
            let mut missing = hello.clone();
            missing[field] = Value::Null;
            assert!(!same_signed_release(&missing, &release));
            assert!(!same_signed_release(
                &hello,
                &signed(serde_json::json!({"delivery": "usb"}))
            ));
            assert!(!same_signed_release(
                &hello,
                &signed(serde_json::json!({"signature": ""}))
            ));
            let mut unsigned: Value = serde_json::from_slice(&release).unwrap();
            unsigned.as_object_mut().unwrap().remove("signature");
            assert!(!same_signed_release(
                &hello,
                &serde_json::to_vec(&unsigned).unwrap()
            ));
            assert!(!same_signed_release(&hello, b"{"));
        }
    }

    struct IdleWire;
    impl Transport for IdleWire {
        fn send(&mut self, _: &[u8], _: Deadline) -> Result<(), Error> {
            Ok(())
        }
        fn receive(&mut self, _: Deadline) -> Result<super::super::Message, Error> {
            Err(Error::Closed)
        }
        fn close(&mut self) {}
    }

    struct ScriptedWire {
        replies: std::collections::VecDeque<super::super::Message>,
        sent: Vec<Vec<u8>>,
    }
    impl Transport for ScriptedWire {
        fn version(&self) -> crate::wire::Version {
            crate::wire::Version::V2
        }
        fn send(&mut self, bytes: &[u8], _: Deadline) -> Result<(), Error> {
            self.sent.push(bytes.to_vec());
            Ok(())
        }
        fn receive(&mut self, _: Deadline) -> Result<super::super::Message, Error> {
            self.replies.pop_front().ok_or(Error::Closed)
        }
        fn close(&mut self) {}
    }
    fn json_message(kind: u16, sequence: u32, value: Value) -> super::super::Message {
        let payload = serde_json::to_vec(&value).unwrap();
        super::super::Message {
            header: crate::wire::Header {
                kind,
                sequence,
                flags: 0,
                length: u32::try_from(payload.len()).unwrap(),
                reserved: 0,
            },
            payload,
        }
    }

    #[test]
    fn boot_update_reconnects_when_gate_has_already_switched_to_runtime() {
        for state in [
            serde_json::json!({}),
            serde_json::json!({"engine_state": "none"}),
            serde_json::json!({"carrot_update": null}),
        ] {
            let cache = tempfile::tempdir().unwrap();
            let hello = serde_json::json!({
                "protocol": 2,
                "carrot_host": "jetson",
                "carrot_boot_update_v1": true,
                "engine_state": "none",
                "loaded": null,
            });
            let wire = ScriptedWire {
                replies: [json_message(2, 1, hello), json_message(13, 3, state)].into(),
                sent: Vec::new(),
            };
            let mut client = Client::app(wire, cache.path().to_owned());
            let err = client.connect().unwrap_err();
            assert!(matches!(err, Error::Closed), "{err}");
            // HELLO, signed manifest, one state query. No second attempt or wait.
            assert_eq!(client.transport.sent.len(), 3);
            let kinds: Vec<u16> = client
                .transport
                .sent
                .iter()
                .map(|bytes| {
                    let header = crate::wire::Header::decode_version(
                        bytes[..32].try_into().unwrap(),
                        crate::wire::Version::V2,
                    )
                    .unwrap();
                    header.kind
                })
                .collect();
            assert_eq!(kinds, [1, 0x4003, 12]);
            let snapshot = client.status.lock().unwrap().clone();
            assert_ne!(snapshot["state"], "updating");
            assert!(snapshot.get("host_update").is_none());
        }
    }

    #[test]
    fn boot_update_keeps_waiting_while_gate_reports_update_in_progress() {
        let cache = tempfile::tempdir().unwrap();
        let hello = serde_json::json!({
            "protocol": 2,
            "carrot_host": "jetson",
            "carrot_boot_update_v1": true,
            "engine_state": "none",
            "loaded": null,
        });
        let wire = ScriptedWire {
            replies: [
                json_message(2, 1, hello),
                json_message(
                    13,
                    3,
                    serde_json::json!({"carrot_update": {"state": "downloading"}}),
                ),
                json_message(
                    13,
                    5,
                    serde_json::json!({"carrot_update": {"state": "ready"}}),
                ),
            ]
            .into(),
            sent: Vec::new(),
        };
        let mut client = Client::app(wire, cache.path().to_owned());
        let err = client.connect().unwrap_err();
        assert!(matches!(err, Error::Closed), "{err}");
        assert_eq!(client.transport.sent.len(), 5);
        let snapshot = client.status.lock().unwrap().clone();
        assert_eq!(snapshot["host_update"]["state"], "ready");
    }

    #[test]
    fn wifi_initial_wait_uses_the_selected_pinned_release() {
        let cache = tempfile::tempdir().unwrap();
        let client = Client::app(IdleWire, cache.path().to_owned());
        let default_pin: Value = serde_json::from_slice(DEFAULT_HOST).unwrap();
        let commit = default_pin["source_commit"].as_str().unwrap().to_owned();
        let hello = serde_json::json!({
            "carrot_host": "jetson",
            "carrot_boot_update_v1": false,
            "carrot_source_commit": commit,
        });
        assert!(!client.wifi_initial_wait(&hello));
        let changed = serde_json::json!({
            "carrot_host": "jetson",
            "carrot_boot_update_v1": false,
            "carrot_source_commit": "0".repeat(40),
        });
        assert!(client.wifi_initial_wait(&changed));
        // A Springbok pick is pinned by springbok_host_release.json, not the default pin.
        crate::jetson_pick::save(cache.path(), "springbok-v1").unwrap();
        let springbok: Value = serde_json::from_slice(SPRINGBOK_HOST).unwrap();
        // Both pins may name one shared host bundle; only a different commit has to wait.
        assert_eq!(
            client.wifi_initial_wait(&hello),
            springbok["source_commit"] != default_pin["source_commit"]
        );
        assert!(client.wifi_initial_wait(&changed));
        let springbok_hello = serde_json::json!({
            "carrot_host": "jetson",
            "carrot_boot_update_v1": false,
            "carrot_source_commit": springbok["source_commit"],
        });
        assert!(!client.wifi_initial_wait(&springbok_hello));
    }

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

    #[test]
    fn springbok_release_shares_the_host_bundle_and_source_commit() {
        // 2026-12-28: every model pin uses the same signed host bundle / source_commit.
        let host: Value = serde_json::from_slice(DEFAULT_HOST).unwrap();
        let spring: Value = serde_json::from_slice(SPRINGBOK_HOST).unwrap();
        if spring.is_null() {
            return;
        }
        assert_eq!(spring["source_commit"], host["source_commit"]);
        assert_eq!(spring["bundle"], host["bundle"]);
        assert_eq!(spring["runtime"], host["runtime"]);
        assert_eq!(spring["model"]["sha256"], crate::jetson_pick::SPRINGBOK_SHA);
        assert_eq!(spring["model"]["url"], crate::jetson_pick::SPRINGBOK_K9_URL);
        assert!(spring["signature"].as_str().is_some_and(|s| !s.is_empty()));
        assert_ne!(spring["signature"], host["signature"]);
        assert_eq!(boot_release("springbok-v1", SPRINGBOK_HOST).unwrap(), SPRINGBOK_HOST);
        // A manifest naming another model identity is still refused.
        let mut wrong = spring.clone();
        wrong["model"]["sha256"] = serde_json::json!("0".repeat(64));
        assert!(boot_release("springbok-v1", serde_json::to_vec(&wrong).unwrap().as_slice()).is_err());
    }
}
