use super::super::{platform, shared::Shared, Error};
use super::{
    camera::Camera,
    diagnostics::{self, Diagnostics},
    publisher::Publisher,
};
use crate::{
    compute::ComputeMode,
    inference::{LaneModel, Recognizer},
    service::{state::Timing, Stream},
};
use std::{
    path::Path,
    sync::{atomic::Ordering, mpsc, Arc},
};

/// How long a recognizer colour outlives its result on the comma's frames.
const RECOGNIZER_COLOUR_NS: u64 = 2_000_000_000;

pub fn run(
    shared: Arc<Shared>,
    publisher: Publisher,
    ready: mpsc::SyncSender<Result<(), Error>>,
    start: mpsc::Receiver<()>,
) -> Result<(), Error> {
    let path = shared.state()?.models[1].path.clone();
    let mut model = LaneModel::load(Path::new(&path));
    // The carrot recognizer, when its bundle is installed: Jetlink App only.
    let mut recognizer = Recognizer::find(Path::new(&path));
    {
        let mut state = shared.state()?;
        state.models[1].loaded = model.loaded();
        state.models[1].error = model.error().to_owned();
    }
    ready
        .send(Ok(()))
        .map_err(|_| Error::Contract("road startup receiver closed"))?;
    if start.recv().is_err() {
        return Ok(());
    }
    let mut camera = Camera::new(Stream::Road);
    let mut diagnostics = Diagnostics::new();
    let mut applied_generation = u64::MAX;
    while shared.running.load(Ordering::Acquire) {
        let result = (|| {
            shared.refresh(false)?;
            let (compute_mode, compute_generation) = {
                let state = shared.state()?;
                (state.compute_mode, state.compute_generation)
            };
            if applied_generation != compute_generation {
                model.set_compute_mode(compute_mode, compute_generation);
                let status = model.compute_status();
                {
                    let mut state = shared.state()?;
                    if state.compute_generation != compute_generation {
                        return Ok(());
                    }
                    state.models[1].loaded = model.loaded();
                    state.models[1].error = model.error().to_owned();
                    state.compute_status[1] = diagnostics::log_fields(status.clone());
                }
                diagnostics.backend(Stream::Road, compute_generation, status);
                applied_generation = compute_generation;
            }
            let recognize = compute_mode == ComputeMode::Tablet
                && recognizer.as_ref().is_some_and(Recognizer::due);
            let (infer, threshold, interval, snapshot) = {
                let state = shared.state()?;
                let status = &state.cameras[1];
                (
                    model.loaded()
                        && state.metrics[1]
                            .ready(platform::monotonic()?, state.settings.lane_interval_seconds),
                    state.settings.lane_threshold,
                    state.settings.lane_interval_seconds,
                    (status.snapshot_response < status.snapshot_request)
                        .then_some(status.snapshot_request),
                )
            };
            camera.receive(&shared, recognize || infer || snapshot.is_some(), |camera| {
                let now = platform::monotonic()?;
                {
                    let mut state = shared.state()?;
                    let status = &mut state.cameras[1];
                    status.last_frame = now;
                    status.error.clear();
                    if let Some(request) = snapshot {
                        status.jpeg = Some(if compute_mode == ComputeMode::Tablet && recognizer.is_some() {
                            camera.snapshot_recognizer()?
                        } else {
                            camera.snapshot()?
                        });
                        status.snapshot_response = request;
                        shared.snapshot.notify_all();
                    }
                }
                if let Some(recognizer) = recognizer.as_mut().filter(|_| recognize) {
                    let frame = camera.frame()?;
                    let started = platform::monotonic()?;
                    let cpu = platform::thread_cpu()?;
                    let outcome = recognizer.run(&frame);
                    let finished = platform::monotonic()?;
                    let thread_cpu_ms = (platform::thread_cpu()? - cpu) * 1000.0;
                    let status = recognizer.status();
                    let mut state = shared.state()?;
                    if state.compute_generation != compute_generation {
                        return Ok(());
                    }
                    state.recognition_status = status.clone();
                    if let Ok((lane, recognition)) = outcome {
                        state.metrics[1].record(Timing {
                            received: now,
                            started,
                            finished,
                            thread_cpu_ms,
                        })?;
                        let detection = serde_json::json!({"result":lane,"recognition":recognition});
                        let stamp = platform::timestamp()?;
                        state.lane = lane;
                        state.lane_updated = stamp;
                        state.recognition = recognition;
                        state.recognition_updated = stamp;
                        drop(state);
                        diagnostics.inference(
                            Stream::Road,
                            camera.frame_id,
                            camera.timestamp_sof,
                            compute_generation,
                            (finished - started) * 1000.0,
                            thread_cpu_ms,
                            serde_json::json!({"mode":3,"effective_backend":"recognizer","fallback_reason":""}),
                            serde_json::json!({}),
                            detection,
                        );
                        return publisher.publish(&shared);
                    }
                    // Refused or failed: the comma's lane model below, at its interval.
                    let local = model.loaded() && state.metrics[1].ready(finished, interval);
                    drop(state);
                    if !local {
                        return Ok(());
                    }
                } else if !infer {
                    return Ok(());
                }
                let frame = camera.frame()?;
                let started = platform::monotonic()?;
                let cpu = platform::thread_cpu()?;
                let result = model.infer(&frame, threshold);
                let finished = platform::monotonic()?;
                let thread_cpu_ms = (platform::thread_cpu()? - cpu) * 1000.0;
                let status = model.compute_status();
                let timing = model.compute_timing();
                let detection = serde_json::json!({"result":result,"confidence_threshold":threshold,
                    "configured_interval_ms":interval*1000.0});
                {
                    let mut state = shared.state()?;
                    if state.compute_generation != compute_generation {
                        return Ok(());
                    }
                    state.compute_status[1] = diagnostics::log_fields(status.clone());
                    state.metrics[1].record(Timing {
                        received: now,
                        started,
                        finished,
                        thread_cpu_ms,
                    })?;
                    let stamp = platform::timestamp()?;
                    let mut result = result;
                    // A frame the App refused: the comma's model knows no
                    // colours, so the recognizer's stay for a moment instead
                    // of flickering to unknown.
                    if crate::vision::fresh(state.recognition_updated, stamp, RECOGNIZER_COLOUR_NS) {
                        if result.left_line >= 0 {
                            result.left_color = state.lane.left_color;
                        }
                        if result.right_line >= 0 {
                            result.right_color = state.lane.right_color;
                        }
                    }
                    state.lane = result;
                    state.lane_updated = stamp;
                }
                diagnostics.inference(
                    Stream::Road,
                    camera.frame_id,
                    camera.timestamp_sof,
                    compute_generation,
                    (finished - started) * 1000.0,
                    thread_cpu_ms,
                    status,
                    timing,
                    detection,
                );
                publisher.publish(&shared)
            })
        })();
        if let Err(error) = result {
            camera.recover(error, &shared)?;
        }
    }
    Ok(())
}
