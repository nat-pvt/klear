//! Real-time event-driven Windows WASAPI microphone engine with:
//! * Lock-free `TripleBuffer` parameter hot-reload (0 RT allocations, 0 RT locks)
//! * Independent Virtual Cable and hot-toggleable A/B Sidetone render sinks via SPSC rings
//! * MMCSS `"Pro Audio"` thread priority
//! * Automatic hotplug & default-device recovery (`IMMNotificationClient` + bounded backoff)

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use klear_ai::{AI_FRAME_SIZE, AI_SAMPLE_RATE, DenoiserEngine};
use klear_dsp::{MicChain, SmoothedParam, db_to_linear, safe_clamp, sanitize_sample};
use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eCapture, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows_core::PCWSTR;

use crate::channel::{expand_mono_to_interleaved, extract_mono};
use crate::config::{EngineStatus, LiveMicParams, MicEngineConfig, SidetoneSource};
use crate::error::{Result, WinAudioError};
use crate::ringbuf::{
    DEFAULT_HIGH_WATERMARK_SAMPLES, DEFAULT_RING_CAPACITY, DEFAULT_TARGET_FILL_SAMPLES,
    RingConsumer, RingProducer, spsc_ring,
};
use crate::telemetry::{AtomicTelemetry, EngineTelemetrySnapshot};
use crate::triple_buffer::{TripleReader, TripleWriter, triple_buffer};
use crate::win::com::{ComGuard, DenormalGuard, MmcssGuard, OwnedHandle, map_win_err};
use crate::win::devices::{create_enumerator, default_device_id, resolve_device};
use crate::win::notifications::{EndpointChangeSignal, EndpointNotificationGuard};

/// Stack buffer size for zero-allocation capture/render chunks.
const RT_CHUNK_FRAMES: usize = AI_FRAME_SIZE;

/// Initial reconnect delay when an endpoint is unplugged or fails.
const INITIAL_RECONNECT_BACKOFF: Duration = Duration::from_millis(250);

/// Maximum reconnect delay so recovery remains responsive without spinning CPU.
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(2);

/// Wait timeout on audio events so shutdown flags are checked promptly even on stalled drivers.
const AUDIO_EVENT_WAIT_MS: u32 = 200;

/// Fallback shared-mode buffer duration (20 ms in 100 ns units) if `hnsBufferDuration = 0` fails.
const FALLBACK_BUFFER_DURATION_HNS: i64 = 200_000;

/// Handle to the running real-time Windows WASAPI microphone engine.
///
/// Dropping [`MicEngine`] gracefully stops all audio threads and releases COM/WASAPI handles.
#[derive(Debug)]
pub struct MicEngine {
    config: MicEngineConfig,
    current_params: LiveMicParams,
    params_writer: TripleWriter<LiveMicParams>,
    sidetone_desired: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    change_signal: Arc<EndpointChangeSignal>,
    telemetry: Arc<AtomicTelemetry>,
    status: Arc<RwLock<EngineStatus>>,
    supervisor: Option<JoinHandle<()>>,
}

impl MicEngine {
    /// Starts the real-time WASAPI microphone engine with `config`.
    ///
    /// # Errors
    /// Returns [`WinAudioError::InvalidConfig`] if `virtual_cable_device_id` and
    /// `sidetone_device_id` explicitly reference the exact same output device, or an OS error
    /// if event/thread setup fails.
    pub fn start(config: MicEngineConfig) -> Result<Self> {
        if let (Some(vc), Some(st)) = (
            config.virtual_cable_device_id.as_deref(),
            config.sidetone_device_id.as_deref(),
        ) {
            if vc.eq_ignore_ascii_case(st) {
                return Err(WinAudioError::InvalidConfig {
                    reason: "virtual cable and sidetone output cannot target the same device"
                        .to_owned(),
                });
            }
        }

        let current_params = config.initial_params.clone();
        let (params_writer, params_reader) = triple_buffer(current_params.clone());
        let sidetone_desired = Arc::new(AtomicBool::new(current_params.sidetone_enabled));
        let shutdown = Arc::new(AtomicBool::new(false));
        let change_signal = EndpointChangeSignal::new()?;
        let telemetry = Arc::new(AtomicTelemetry::new());
        let status = Arc::new(RwLock::new(EngineStatus::Reconnecting {
            reason: "initializing audio streams".to_owned(),
        }));

        let sup_config = config.clone();
        let sup_sidetone_desired = Arc::clone(&sidetone_desired);
        let sup_shutdown = Arc::clone(&shutdown);
        let sup_signal = Arc::clone(&change_signal);
        let sup_telemetry = Arc::clone(&telemetry);
        let sup_status = Arc::clone(&status);

        let supervisor = thread::Builder::new()
            .name("klear-audio-supervisor".to_owned())
            .spawn(move || {
                run_supervisor(
                    &sup_config,
                    params_reader,
                    &sup_sidetone_desired,
                    &sup_shutdown,
                    &sup_signal,
                    &sup_telemetry,
                    &sup_status,
                );
            })
            .map_err(|e| WinAudioError::Engine {
                message: format!("failed to spawn audio supervisor thread: {e}"),
            })?;

        Ok(Self {
            config,
            current_params,
            params_writer,
            sidetone_desired,
            shutdown,
            change_signal,
            telemetry,
            status,
            supervisor: Some(supervisor),
        })
    }

    /// Returns the static endpoint routing configuration this engine was started with.
    #[must_use]
    pub const fn config(&self) -> &MicEngineConfig {
        &self.config
    }

    /// Returns the latest live parameters published by the control thread.
    #[must_use]
    pub const fn current_params(&self) -> &LiveMicParams {
        &self.current_params
    }

    /// Atomically publishes updated DSP, AI denoiser, channel, and sidetone parameters wait-free.
    ///
    /// Hot-toggling `params.sidetone_enabled` starts or stops the sidetone render stream cleanly
    /// without interrupting capture or virtual cable output.
    pub fn update_params(&mut self, params: LiveMicParams) {
        let sidetone_changed = self.current_params.sidetone_enabled != params.sidetone_enabled;
        self.sidetone_desired
            .store(params.sidetone_enabled, Ordering::Release);
        self.params_writer.publish(params.clone());
        self.current_params = params;
        if sidetone_changed {
            self.change_signal.notify_wake();
        }
    }

    /// Convenience helper to update only the microphone DSP chain config wait-free.
    pub fn set_mic_config(&mut self, mic: klear_dsp::MicChainConfig) {
        let mut next = self.current_params.clone();
        next.mic = mic;
        self.update_params(next);
    }

    /// Convenience helper to toggle master microphone bypass wait-free.
    pub fn set_mic_bypass(&mut self, bypass: bool) {
        let mut next = self.current_params.clone();
        next.mic.bypass = bypass;
        self.update_params(next);
    }

    /// Convenience helper to switch the active AI denoiser mode wait-free.
    pub fn set_denoiser_mode(&mut self, mode: klear_ai::DenoiserMode) {
        let mut next = self.current_params.clone();
        next.denoiser_mode = mode;
        self.update_params(next);
    }

    /// Convenience helper to toggle live headphone sidetone on/off without interrupting capture.
    pub fn set_sidetone_enabled(&mut self, enabled: bool) {
        let mut next = self.current_params.clone();
        next.sidetone_enabled = enabled;
        self.update_params(next);
    }

    /// Convenience helper to switch live A/B sidetone source (`Processed` vs `Raw`) click-free.
    pub fn set_sidetone_source(&mut self, source: SidetoneSource) {
        let mut next = self.current_params.clone();
        next.sidetone_source = source;
        self.update_params(next);
    }

    /// Convenience helper to adjust sidetone monitoring trim gain in dB (`-30.0..=12.0`).
    pub fn set_sidetone_gain_db(&mut self, gain_db: f32) {
        let mut next = self.current_params.clone();
        next.sidetone_gain_db = safe_clamp(gain_db, -30.0, 12.0, 0.0);
        self.update_params(next);
    }

    /// Reads the latest lock-free VU-meter, VAD, CPU, and drift/underrun telemetry snapshot.
    #[must_use]
    pub fn telemetry(&self) -> EngineTelemetrySnapshot {
        self.telemetry.snapshot()
    }

    /// Returns the current lifecycle status (`Running`, `Reconnecting`, `Stopped`, `Faulted`).
    #[must_use]
    pub fn status(&self) -> EngineStatus {
        self.status
            .read()
            .map_or(EngineStatus::Stopped, |guard| guard.clone())
    }

    /// Stops all audio threads cleanly and waits for them to join.
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.change_signal.notify_wake();
        if let Some(handle) = self.supervisor.take() {
            let _ = handle.join();
        }
        set_status(&self.status, EngineStatus::Stopped);
    }
}

impl Drop for MicEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

struct CaptureResources {
    params_reader: TripleReader<LiveMicParams>,
    vc_tx: RingProducer,
    st_tx: RingProducer,
    mic_chain: MicChain,
    denoiser: DenoiserEngine,
}

struct RunningWorker<T> {
    stop_flag: Arc<AtomicBool>,
    faulted_flag: Arc<AtomicBool>,
    wake_event: Arc<OwnedHandle>,
    active_device_id: String,
    handle: JoinHandle<(T, Option<String>)>,
}

impl<T> RunningWorker<T> {
    fn is_faulted(&self) -> bool {
        self.faulted_flag.load(Ordering::Acquire)
    }

    fn stop_and_reclaim(self) -> Option<(T, Option<String>)> {
        self.stop_flag.store(true, Ordering::Release);
        // SAFETY: `wake_event` is an owned valid Win32 event handle.
        let _ = unsafe { SetEvent(self.wake_event.raw()) };
        self.handle.join().ok()
    }
}

#[allow(clippy::too_many_lines)]
fn run_supervisor(
    config: &MicEngineConfig,
    params_reader: TripleReader<LiveMicParams>,
    sidetone_desired: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
    change_signal: &Arc<EndpointChangeSignal>,
    telemetry: &Arc<AtomicTelemetry>,
    status: &Arc<RwLock<EngineStatus>>,
) {
    let Ok(_com) = ComGuard::init_mta() else {
        set_status(
            status,
            EngineStatus::Faulted {
                reason: "failed to initialize COM on supervisor thread".to_owned(),
            },
        );
        return;
    };

    let enumerator = match create_enumerator() {
        Ok(e) => e,
        Err(err) => {
            set_status(
                status,
                EngineStatus::Faulted {
                    reason: err.to_string(),
                },
            );
            return;
        }
    };

    let _notif_guard =
        EndpointNotificationGuard::register(enumerator.clone(), Arc::clone(change_signal)).ok();

    let (vc_tx, mut vc_rx_slot) = {
        let (tx, rx) = spsc_ring(DEFAULT_RING_CAPACITY);
        (tx, Some(rx))
    };
    let (st_tx, mut st_rx_slot) = {
        let (tx, rx) = spsc_ring(DEFAULT_RING_CAPACITY);
        (tx, Some(rx))
    };

    let vc_sink_active = Arc::new(AtomicBool::new(false));
    let st_sink_active = Arc::new(AtomicBool::new(false));

    let initial_mic = config.initial_params.mic.clone();
    let initial_denoiser = config.initial_params.denoiser_mode;
    let mut capture_res = Some(Box::new(CaptureResources {
        params_reader,
        vc_tx,
        st_tx,
        mic_chain: MicChain::new(AI_SAMPLE_RATE as f32, initial_mic),
        denoiser: DenoiserEngine::new(initial_denoiser),
    }));

    let mut capture_worker: Option<RunningWorker<Box<CaptureResources>>> = None;
    let mut vc_worker: Option<RunningWorker<RingConsumer>> = None;
    let mut st_worker: Option<RunningWorker<RingConsumer>> = None;

    let mut backoff = INITIAL_RECONNECT_BACKOFF;
    let mut next_retry_at = Instant::now();

    while !shutdown.load(Ordering::Acquire) {
        let (cap_default_changed, ren_default_changed, _topo_changed) = change_signal.take_flags();

        // 1. Reclaim any worker that faulted (e.g., AUDCLNT_E_DEVICE_INVALIDATED)
        let mut last_error: Option<String> = None;

        if capture_worker
            .as_ref()
            .is_some_and(RunningWorker::is_faulted)
        {
            if let Some(worker) = capture_worker.take() {
                if let Some((mut res, err)) = worker.stop_and_reclaim() {
                    res.mic_chain.reset();
                    capture_res = Some(res);
                    if let Some(msg) = err {
                        last_error = Some(msg);
                    }
                } else {
                    set_status(
                        status,
                        EngineStatus::Faulted {
                            reason: "capture thread exited unexpectedly".to_owned(),
                        },
                    );
                    return;
                }
            }
        }
        if vc_worker.as_ref().is_some_and(RunningWorker::is_faulted) {
            vc_sink_active.store(false, Ordering::Release);
            if let Some(worker) = vc_worker.take() {
                if let Some((mut rx, err)) = worker.stop_and_reclaim() {
                    rx.clear();
                    vc_rx_slot = Some(rx);
                    if let Some(msg) = err {
                        last_error = Some(msg);
                    }
                }
            }
        }
        if st_worker.as_ref().is_some_and(RunningWorker::is_faulted) {
            st_sink_active.store(false, Ordering::Release);
            if let Some(worker) = st_worker.take() {
                if let Some((mut rx, err)) = worker.stop_and_reclaim() {
                    rx.clear();
                    st_rx_slot = Some(rx);
                    if let Some(msg) = err {
                        last_error = Some(msg);
                    }
                }
            }
        }

        // 2. Track Windows default device changes when configured with `None` ("follow default")
        if cap_default_changed && config.input_device_id.is_none() {
            if let Some(ref worker) = capture_worker {
                let current_default = default_device_id(&enumerator, eCapture, eConsole);
                if current_default.as_deref() != Some(worker.active_device_id.as_str()) {
                    if let Some(old) = capture_worker.take() {
                        if let Some((mut res, _)) = old.stop_and_reclaim() {
                            res.mic_chain.reset();
                            capture_res = Some(res);
                        }
                    }
                    next_retry_at = Instant::now();
                }
            }
        }

        if ren_default_changed && config.sidetone_device_id.is_none() {
            if let Some(ref worker) = st_worker {
                let current_default = default_device_id(&enumerator, eRender, eConsole);
                if current_default.as_deref() != Some(worker.active_device_id.as_str()) {
                    st_sink_active.store(false, Ordering::Release);
                    if let Some(old) = st_worker.take() {
                        if let Some((mut rx, _)) = old.stop_and_reclaim() {
                            rx.clear();
                            st_rx_slot = Some(rx);
                        }
                    }
                    next_retry_at = Instant::now();
                }
            }
        }

        // 3. Hot-stop Sidetone render stream immediately when user disables sidetone
        let want_sidetone = sidetone_desired.load(Ordering::Acquire);
        if !want_sidetone && st_worker.is_some() {
            st_sink_active.store(false, Ordering::Release);
            if let Some(old) = st_worker.take() {
                if let Some((mut rx, _)) = old.stop_and_reclaim() {
                    rx.clear();
                    st_rx_slot = Some(rx);
                }
            }
        }

        // 4. Start or reconnect missing required streams if backoff allows
        let want_vc = config.virtual_cable_device_id.is_some();
        let needs_capture = capture_worker.is_none();
        let needs_vc = want_vc && vc_worker.is_none();
        let needs_st = want_sidetone && st_worker.is_none();

        let mut any_start_failed = false;

        if (needs_capture || needs_vc || needs_st) && Instant::now() >= next_retry_at {
            if needs_capture {
                if let Some(res) = capture_res.take() {
                    match spawn_capture_worker(
                        &enumerator,
                        config.input_device_id.as_deref(),
                        res,
                        Arc::clone(&vc_sink_active),
                        Arc::clone(&st_sink_active),
                        Arc::clone(change_signal),
                        Arc::clone(telemetry),
                    ) {
                        Ok(worker) => {
                            capture_worker = Some(worker);
                        }
                        Err((returned_res, err)) => {
                            capture_res = Some(returned_res);
                            last_error = Some(err.to_string());
                            any_start_failed = true;
                        }
                    }
                }
            }

            if needs_vc {
                if let Some(mut rx) = vc_rx_slot.take() {
                    rx.clear();
                    match spawn_render_worker(
                        "klear-wasapi-vc",
                        &enumerator,
                        config.virtual_cable_device_id.as_deref(),
                        rx,
                        Arc::clone(change_signal),
                        Arc::clone(telemetry),
                    ) {
                        Ok(worker) => {
                            vc_worker = Some(worker);
                            vc_sink_active.store(true, Ordering::Release);
                        }
                        Err((returned_rx, err)) => {
                            vc_rx_slot = Some(returned_rx);
                            last_error = Some(err.to_string());
                            any_start_failed = true;
                        }
                    }
                }
            }

            if needs_st {
                // Guard against dynamic default output colliding with configured virtual cable
                let effective_st_id = config
                    .sidetone_device_id
                    .clone()
                    .or_else(|| default_device_id(&enumerator, eRender, eConsole));
                let collides_with_vc = config
                    .virtual_cable_device_id
                    .as_deref()
                    .zip(effective_st_id.as_deref())
                    .is_some_and(|(vc, st)| vc.eq_ignore_ascii_case(st));

                if collides_with_vc {
                    last_error = Some(
                        "sidetone skipped: default output matches virtual cable device".to_owned(),
                    );
                } else if let Some(mut rx) = st_rx_slot.take() {
                    rx.clear();
                    match spawn_render_worker(
                        "klear-wasapi-sidetone",
                        &enumerator,
                        config.sidetone_device_id.as_deref(),
                        rx,
                        Arc::clone(change_signal),
                        Arc::clone(telemetry),
                    ) {
                        Ok(worker) => {
                            st_worker = Some(worker);
                            st_sink_active.store(true, Ordering::Release);
                        }
                        Err((returned_rx, err)) => {
                            st_rx_slot = Some(returned_rx);
                            last_error = Some(err.to_string());
                            any_start_failed = true;
                        }
                    }
                }
            }

            if any_start_failed {
                next_retry_at = Instant::now() + backoff;
                backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
            } else {
                backoff = INITIAL_RECONNECT_BACKOFF;
            }
        }

        // 5. Update externally visible engine status
        let healthy = capture_worker.is_some()
            && (!want_vc || vc_worker.is_some())
            && (!want_sidetone || st_worker.is_some());

        if healthy {
            set_status(status, EngineStatus::Running);
        } else {
            let reason = last_error.unwrap_or_else(|| "waiting for audio device".to_owned());
            set_status(status, EngineStatus::Reconnecting { reason });
        }

        // 6. Sleep efficiently until either an endpoint event, fault, sidetone toggle, or retry timer
        let wait_ms = if healthy {
            500_u32
        } else {
            let remaining = next_retry_at.saturating_duration_since(Instant::now());
            (remaining.as_millis() as u32).clamp(25, 500)
        };
        // SAFETY: `wake_handle()` is a valid owned Win32 event handle.
        let _ = unsafe { WaitForSingleObject(change_signal.wake_handle(), wait_ms) };
    }

    // Graceful teardown: stop render sinks before capture so no stale buffers remain active.
    vc_sink_active.store(false, Ordering::Release);
    st_sink_active.store(false, Ordering::Release);
    if let Some(worker) = st_worker.take() {
        let _ = worker.stop_and_reclaim();
    }
    if let Some(worker) = vc_worker.take() {
        let _ = worker.stop_and_reclaim();
    }
    if let Some(worker) = capture_worker.take() {
        let _ = worker.stop_and_reclaim();
    }
    set_status(status, EngineStatus::Stopped);
}

fn spawn_capture_worker(
    enumerator: &IMMDeviceEnumerator,
    device_id: Option<&str>,
    resources: Box<CaptureResources>,
    vc_sink_active: Arc<AtomicBool>,
    st_sink_active: Arc<AtomicBool>,
    change_signal: Arc<EndpointChangeSignal>,
    telemetry: Arc<AtomicTelemetry>,
) -> std::result::Result<RunningWorker<Box<CaptureResources>>, (Box<CaptureResources>, WinAudioError)>
{
    let device = match resolve_device(enumerator, eCapture, device_id) {
        Ok(d) => d,
        Err(e) => return Err((resources, e)),
    };
    let resolved_id = match crate::win::devices::device_id_and_name(&device) {
        Ok((id, _)) => id,
        Err(e) => return Err((resources, e)),
    };

    let event_handle = match create_auto_reset_event() {
        Ok(h) => Arc::new(h),
        Err(e) => return Err((resources, e)),
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let faulted_flag = Arc::new(AtomicBool::new(false));

    let t_stop = Arc::clone(&stop_flag);
    let t_faulted = Arc::clone(&faulted_flag);
    let t_event = Arc::clone(&event_handle);
    let t_id = resolved_id.clone();

    let handle = thread::Builder::new()
        .name("klear-wasapi-capture".to_owned())
        .spawn(move || {
            let mut res = resources;
            let err = run_capture_loop(
                &t_id,
                &mut res,
                &t_stop,
                &t_event,
                &vc_sink_active,
                &st_sink_active,
                &telemetry,
            )
            .err()
            .map(|e| e.to_string());

            if !t_stop.load(Ordering::Acquire) {
                t_faulted.store(true, Ordering::Release);
                change_signal.notify_wake();
            }
            (res, err)
        });

    match handle {
        Ok(h) => Ok(RunningWorker {
            stop_flag,
            faulted_flag,
            wake_event: event_handle,
            active_device_id: resolved_id,
            handle: h,
        }),
        Err(e) => Err((
            // Thread failed to spawn: cannot happen without OS thread exhaustion, but preserve safety.
            Box::new(CaptureResources {
                params_reader: triple_buffer(LiveMicParams::default()).1,
                vc_tx: spsc_ring(64).0,
                st_tx: spsc_ring(64).0,
                mic_chain: MicChain::new(
                    AI_SAMPLE_RATE as f32,
                    klear_dsp::MicChainConfig::default(),
                ),
                denoiser: DenoiserEngine::default(),
            }),
            WinAudioError::Engine {
                message: format!("failed to spawn capture thread: {e}"),
            },
        )),
    }
}

fn spawn_render_worker(
    thread_name: &str,
    enumerator: &IMMDeviceEnumerator,
    device_id: Option<&str>,
    consumer: RingConsumer,
    change_signal: Arc<EndpointChangeSignal>,
    telemetry: Arc<AtomicTelemetry>,
) -> std::result::Result<RunningWorker<RingConsumer>, (RingConsumer, WinAudioError)> {
    let device = match resolve_device(enumerator, eRender, device_id) {
        Ok(d) => d,
        Err(e) => return Err((consumer, e)),
    };
    let resolved_id = match crate::win::devices::device_id_and_name(&device) {
        Ok((id, _)) => id,
        Err(e) => return Err((consumer, e)),
    };

    let event_handle = match create_auto_reset_event() {
        Ok(h) => Arc::new(h),
        Err(e) => return Err((consumer, e)),
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let faulted_flag = Arc::new(AtomicBool::new(false));

    let t_stop = Arc::clone(&stop_flag);
    let t_faulted = Arc::clone(&faulted_flag);
    let t_event = Arc::clone(&event_handle);
    let t_id = resolved_id.clone();

    let handle = thread::Builder::new()
        .name(thread_name.to_owned())
        .spawn(move || {
            let mut rx = consumer;
            let err = run_render_loop(&t_id, &mut rx, &t_stop, &t_event, &telemetry)
                .err()
                .map(|e| e.to_string());

            if !t_stop.load(Ordering::Acquire) {
                t_faulted.store(true, Ordering::Release);
                change_signal.notify_wake();
            }
            (rx, err)
        });

    match handle {
        Ok(h) => Ok(RunningWorker {
            stop_flag,
            faulted_flag,
            wake_event: event_handle,
            active_device_id: resolved_id,
            handle: h,
        }),
        Err(e) => Err((
            spsc_ring(64).1,
            WinAudioError::Engine {
                message: format!("failed to spawn render thread '{thread_name}': {e}"),
            },
        )),
    }
}

/// Real-time WASAPI capture + DSP/AI processing loop.
///
/// Once `audio_client.Start()` succeeds, the inner loop performs strictly zero heap allocations
/// and acquires zero locks.
#[allow(clippy::too_many_lines)]
fn run_capture_loop(
    device_id: &str,
    res: &mut CaptureResources,
    stop_flag: &AtomicBool,
    event_handle: &OwnedHandle,
    vc_sink_active: &AtomicBool,
    st_sink_active: &AtomicBool,
    telemetry: &AtomicTelemetry,
) -> Result<()> {
    let _com = ComGuard::init_mta()?;
    let _mmcss = MmcssGuard::enter_pro_audio();
    let _denorm = DenormalGuard::enable();
    let enumerator = create_enumerator()?;
    let device = resolve_device(&enumerator, eCapture, Some(device_id))?;

    let (audio_client, channels) = init_shared_48k_float_client(&device, event_handle)?;
    // SAFETY: `audio_client` was initialized for capture; `IAudioCaptureClient` is supported.
    let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
        .map_err(|e| map_win_err("IAudioClient::GetService(IAudioCaptureClient)", &e))?;

    // Sync initial parameters off the hot path before starting capture.
    let _ = res.params_reader.poll_update();
    let init_params = res.params_reader.current();
    res.mic_chain.set_config(init_params.mic.clone());
    res.denoiser.set_mode(init_params.denoiser_mode);
    let mut channel_mode = init_params.input_channel_mode;
    let mut raw_mix = SmoothedParam::new(
        if matches!(init_params.sidetone_source, SidetoneSource::Raw) {
            1.0
        } else {
            0.0
        },
        8.0,
        AI_SAMPLE_RATE as f32,
    );
    let mut st_gain = SmoothedParam::new(
        db_to_linear(safe_clamp(init_params.sidetone_gain_db, -30.0, 12.0, 0.0)),
        8.0,
        AI_SAMPLE_RATE as f32,
    );

    // Pre-allocated stack buffers for strictly zero-allocation real-time audio processing.
    let mut stage_in = [0.0_f32; AI_FRAME_SIZE];
    let mut stage_len = 0_usize;
    let mut extract_scratch = [0.0_f32; RT_CHUNK_FRAMES];
    let mut raw_frame = [0.0_f32; AI_FRAME_SIZE];
    let mut proc_frame = [0.0_f32; AI_FRAME_SIZE];
    let mut st_frame = [0.0_f32; AI_FRAME_SIZE];
    let mut cpu_ema = 0.0_f32;

    // SAFETY: `audio_client` is initialized and event handle is configured.
    unsafe { audio_client.Start() }.map_err(|e| map_win_err("IAudioClient::Start(capture)", &e))?;

    let loop_result: Result<()> = (|| {
        while !stop_flag.load(Ordering::Acquire) {
            // SAFETY: `event_handle` is a valid owned Win32 event handle.
            let wait_res = unsafe { WaitForSingleObject(event_handle.raw(), AUDIO_EVENT_WAIT_MS) };
            if stop_flag.load(Ordering::Acquire) {
                break;
            }
            if wait_res != WAIT_OBJECT_0 && wait_res != WAIT_TIMEOUT {
                return Err(WinAudioError::Engine {
                    message: format!("capture event wait failed (code {})", wait_res.0),
                });
            }

            loop {
                // SAFETY: `capture_client` is a valid `IAudioCaptureClient`.
                let packet_frames = unsafe { capture_client.GetNextPacketSize() }
                    .map_err(|e| map_win_err("IAudioCaptureClient::GetNextPacketSize", &e))?;
                if packet_frames == 0 {
                    break;
                }

                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut frames_avail: u32 = 0;
                let mut flags: u32 = 0;
                // SAFETY: Output pointers are valid local variables; buffer released below.
                unsafe {
                    capture_client.GetBuffer(
                        &raw mut data_ptr,
                        &raw mut frames_avail,
                        &raw mut flags,
                        None,
                        None,
                    )
                }
                .map_err(|e| map_win_err("IAudioCaptureClient::GetBuffer", &e))?;

                let total_frames = frames_avail as usize;
                let is_silent =
                    (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();

                let mut offset = 0_usize;
                while offset < total_frames {
                    let chunk_frames = (total_frames - offset).min(RT_CHUNK_FRAMES);

                    if is_silent {
                        extract_scratch[..chunk_frames].fill(0.0);
                    } else {
                        let sample_offset = offset * channels;
                        let sample_count = chunk_frames * channels;
                        // SAFETY: WASAPI guarantees `data_ptr` holds `total_frames * channels`
                        // 32-bit IEEE float samples (4-byte aligned) until `ReleaseBuffer`.
                        #[allow(clippy::cast_ptr_alignment)]
                        let interleaved = unsafe {
                            debug_assert_eq!(data_ptr.align_offset(align_of::<f32>()), 0);
                            std::slice::from_raw_parts(
                                data_ptr.cast::<f32>().add(sample_offset),
                                sample_count,
                            )
                        };
                        let _ = extract_mono(
                            interleaved,
                            channels,
                            channel_mode,
                            &mut extract_scratch[..chunk_frames],
                        );
                    }

                    // Stage into exact 480-sample (10 ms) AI frames.
                    let mut src_pos = 0_usize;
                    while src_pos < chunk_frames {
                        let need = AI_FRAME_SIZE - stage_len;
                        let take = (chunk_frames - src_pos).min(need);
                        stage_in[stage_len..stage_len + take]
                            .copy_from_slice(&extract_scratch[src_pos..src_pos + take]);
                        stage_len += take;
                        src_pos += take;

                        if stage_len == AI_FRAME_SIZE {
                            // Poll wait-free triple buffer for any live control updates.
                            if res.params_reader.poll_update() {
                                let p = res.params_reader.current();
                                res.mic_chain.set_config(p.mic.clone());
                                res.denoiser.set_mode(p.denoiser_mode);
                                channel_mode = p.input_channel_mode;
                                raw_mix.set_target(
                                    if matches!(p.sidetone_source, SidetoneSource::Raw) {
                                        1.0
                                    } else {
                                        0.0
                                    },
                                );
                                st_gain.set_target(db_to_linear(safe_clamp(
                                    p.sidetone_gain_db,
                                    -30.0,
                                    12.0,
                                    0.0,
                                )));
                            }

                            raw_frame.copy_from_slice(&stage_in);
                            proc_frame.copy_from_slice(&stage_in);

                            let t0 = Instant::now();
                            let mut vad = 1.0_f32;
                            let mic_tel =
                                res.mic_chain
                                    .process_block_with_denoiser(&mut proc_frame, |buf| {
                                        vad = res.denoiser.process_block(buf);
                                    });
                            let frame_cpu_pct =
                                (t0.elapsed().as_secs_f32() / 0.010_f32) * 100.0_f32;
                            cpu_ema = if cpu_ema == 0.0 {
                                frame_cpu_pct
                            } else {
                                cpu_ema * 0.85 + frame_cpu_pct * 0.15
                            };
                            telemetry.publish_mic(mic_tel, vad, cpu_ema);

                            if vc_sink_active.load(Ordering::Relaxed)
                                && res.vc_tx.push_slice(&proc_frame) < AI_FRAME_SIZE
                            {
                                telemetry.record_capture_overrun();
                            }

                            if st_sink_active.load(Ordering::Relaxed) {
                                for i in 0..AI_FRAME_SIZE {
                                    let mix = raw_mix.advance();
                                    let gain = st_gain.advance();
                                    let blended = proc_frame[i] * (1.0 - mix) + raw_frame[i] * mix;
                                    st_frame[i] = sanitize_sample(blended * gain);
                                }
                                if res.st_tx.push_slice(&st_frame) < AI_FRAME_SIZE {
                                    telemetry.record_capture_overrun();
                                }
                            } else {
                                // Keep smoothers settled while sidetone is off so enabling is instant.
                                raw_mix.reset(raw_mix.target());
                                st_gain.reset(st_gain.target());
                            }

                            stage_len = 0;
                        }
                    }

                    offset += chunk_frames;
                }

                // SAFETY: Releases the exact `frames_avail` acquired by `GetBuffer`.
                unsafe { capture_client.ReleaseBuffer(frames_avail) }
                    .map_err(|e| map_win_err("IAudioCaptureClient::ReleaseBuffer", &e))?;
            }
        }
        Ok(())
    })();

    // SAFETY: Always stop `audio_client` cleanly before releasing COM references.
    let _ = unsafe { audio_client.Stop() };
    loop_result
}

/// Real-time WASAPI render loop (used for both Virtual Cable output and Sidetone headphones).
///
/// Once `audio_client.Start()` succeeds, the inner loop performs strictly zero heap allocations
/// and acquires zero locks.
fn run_render_loop(
    device_id: &str,
    consumer: &mut RingConsumer,
    stop_flag: &AtomicBool,
    event_handle: &OwnedHandle,
    telemetry: &AtomicTelemetry,
) -> Result<()> {
    let _com = ComGuard::init_mta()?;
    let _mmcss = MmcssGuard::enter_pro_audio();
    let _denorm = DenormalGuard::enable();
    let enumerator = create_enumerator()?;
    let device = resolve_device(&enumerator, eRender, Some(device_id))?;

    let (audio_client, channels) = init_shared_48k_float_client(&device, event_handle)?;
    // SAFETY: `audio_client` is initialized.
    let buffer_frames = unsafe { audio_client.GetBufferSize() }
        .map_err(|e| map_win_err("IAudioClient::GetBufferSize", &e))?;
    // SAFETY: `audio_client` was initialized for render; `IAudioRenderClient` is supported.
    let render_client: IAudioRenderClient = unsafe { audio_client.GetService() }
        .map_err(|e| map_win_err("IAudioClient::GetService(IAudioRenderClient)", &e))?;

    // Prime render buffer with silence before Start() per WASAPI specification.
    // SAFETY: `buffer_frames` equals full buffer size on a stopped stream.
    let _prime_ptr = unsafe { render_client.GetBuffer(buffer_frames) }
        .map_err(|e| map_win_err("IAudioRenderClient::GetBuffer(prime)", &e))?;
    // SAFETY: Matches `GetBuffer(buffer_frames)` above with `AUDCLNT_BUFFERFLAGS_SILENT`.
    unsafe { render_client.ReleaseBuffer(buffer_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) }
        .map_err(|e| map_win_err("IAudioRenderClient::ReleaseBuffer(prime)", &e))?;

    let mut mono_scratch = [0.0_f32; RT_CHUNK_FRAMES];

    // SAFETY: `audio_client` is initialized, primed, and event handle is set.
    unsafe { audio_client.Start() }.map_err(|e| map_win_err("IAudioClient::Start(render)", &e))?;

    let loop_result: Result<()> = (|| {
        while !stop_flag.load(Ordering::Acquire) {
            // SAFETY: `event_handle` is a valid owned Win32 event handle.
            let wait_res = unsafe { WaitForSingleObject(event_handle.raw(), AUDIO_EVENT_WAIT_MS) };
            if stop_flag.load(Ordering::Acquire) {
                break;
            }
            if wait_res != WAIT_OBJECT_0 && wait_res != WAIT_TIMEOUT {
                return Err(WinAudioError::Engine {
                    message: format!("render event wait failed (code {})", wait_res.0),
                });
            }

            // SAFETY: `audio_client` is running.
            let padding = unsafe { audio_client.GetCurrentPadding() }
                .map_err(|e| map_win_err("IAudioClient::GetCurrentPadding", &e))?;
            let writable = buffer_frames.saturating_sub(padding) as usize;
            if writable == 0 {
                continue;
            }

            // SAFETY: `writable <= buffer_frames - padding`; released immediately below.
            let out_ptr = unsafe { render_client.GetBuffer(writable as u32) }
                .map_err(|e| map_win_err("IAudioRenderClient::GetBuffer", &e))?;
            if out_ptr.is_null() {
                // SAFETY: Release 0 frames on unexpected null pointer.
                let _ = unsafe { render_client.ReleaseBuffer(0, 0) };
                continue;
            }

            let mut frames_written = 0_usize;
            while frames_written < writable {
                let chunk = (writable - frames_written).min(RT_CHUNK_FRAMES);
                let stats = consumer.read_with_drift_control(
                    &mut mono_scratch[..chunk],
                    DEFAULT_TARGET_FILL_SAMPLES,
                    DEFAULT_HIGH_WATERMARK_SAMPLES,
                );
                if stats.underrun {
                    telemetry.record_render_underrun();
                }
                if stats.drift_dropped > 0 {
                    telemetry.record_render_drift_drop(stats.drift_dropped);
                }

                let sample_offset = frames_written * channels;
                let sample_count = chunk * channels;
                // SAFETY: WASAPI guarantees `out_ptr` is valid writable 32-bit IEEE float memory
                // (4-byte aligned) for `writable * channels` samples until `ReleaseBuffer`.
                #[allow(clippy::cast_ptr_alignment)]
                let dst = unsafe {
                    debug_assert_eq!(out_ptr.align_offset(align_of::<f32>()), 0);
                    std::slice::from_raw_parts_mut(
                        out_ptr.cast::<f32>().add(sample_offset),
                        sample_count,
                    )
                };
                let _ = expand_mono_to_interleaved(&mono_scratch[..chunk], 1.0, channels, dst);
                frames_written += chunk;
            }

            // SAFETY: Releases the exact `writable` frames acquired from `GetBuffer`.
            unsafe { render_client.ReleaseBuffer(writable as u32, 0) }
                .map_err(|e| map_win_err("IAudioRenderClient::ReleaseBuffer", &e))?;
        }
        Ok(())
    })();

    // SAFETY: Always stop `audio_client` cleanly before releasing COM references.
    let _ = unsafe { audio_client.Stop() };
    loop_result
}

/// Activates and initializes a shared-mode 48 kHz IEEE float `IAudioClient` with
/// `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_EVENTCALLBACK`.
fn init_shared_48k_float_client(
    device: &IMMDevice,
    event_handle: &OwnedHandle,
) -> Result<(IAudioClient, usize)> {
    // SAFETY: `device` is a valid `IMMDevice`.
    let audio_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| map_win_err("IMMDevice::Activate(IAudioClient)", &e))?;

    // Inspect native mix format to preserve channel count (1 ch USB mic, 2 ch XLR/stereo, etc.).
    // SAFETY: `audio_client` is valid; returned pointer is freed immediately via `CoTaskMemFree`.
    let mix_ptr = unsafe { audio_client.GetMixFormat() }
        .map_err(|e| map_win_err("IAudioClient::GetMixFormat", &e))?;
    let (channels, channel_mask) = extract_mix_channels_and_mask(mix_ptr);
    // SAFETY: `mix_ptr` was allocated by `GetMixFormat` via `CoTaskMemAlloc`.
    unsafe {
        CoTaskMemFree(Some(mix_ptr.cast::<c_void>()));
    }

    let format = build_48k_float_extensible(channels, channel_mask);
    let stream_flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

    let format_ptr: *const WAVEFORMATEX = (&raw const format).cast::<WAVEFORMATEX>();

    // First attempt minimal-latency engine period (`hnsBufferDuration = 0`), falling back to 20 ms.
    // SAFETY: `format_ptr` points to a valid `WAVEFORMATEXTENSIBLE` whose `Format.cbSize == 22`.
    let init_res = unsafe {
        audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            stream_flags,
            0,
            0,
            format_ptr,
            None,
        )
    };
    if init_res.is_err() {
        // SAFETY: Same valid `WAVEFORMATEXTENSIBLE` pointer with explicit 20 ms shared buffer.
        unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                stream_flags,
                FALLBACK_BUFFER_DURATION_HNS,
                0,
                format_ptr,
                None,
            )
        }
        .map_err(|e| map_win_err("IAudioClient::Initialize", &e))?;
    }

    // SAFETY: `event_handle` is a valid owned Win32 event handle that outlives the stream.
    unsafe { audio_client.SetEventHandle(event_handle.raw()) }
        .map_err(|e| map_win_err("IAudioClient::SetEventHandle", &e))?;

    Ok((audio_client, usize::from(channels)))
}

fn extract_mix_channels_and_mask(mix_ptr: *const WAVEFORMATEX) -> (u16, u32) {
    if mix_ptr.is_null() {
        return (2, 0x3);
    }
    // SAFETY: `mix_ptr` is a valid `WAVEFORMATEX` returned by `GetMixFormat`.
    // Fields are read via unaligned copies because `WAVEFORMATEX` is `packed(1)`.
    let (raw_ch, tag, cb_size) = unsafe {
        (
            std::ptr::addr_of!((*mix_ptr).nChannels).read_unaligned(),
            std::ptr::addr_of!((*mix_ptr).wFormatTag).read_unaligned(),
            std::ptr::addr_of!((*mix_ptr).cbSize).read_unaligned(),
        )
    };
    let channels = raw_ch.clamp(1, 8);
    let mask = if u32::from(tag) == WAVE_FORMAT_EXTENSIBLE && cb_size >= 22 {
        let ext_ptr = mix_ptr.cast::<WAVEFORMATEXTENSIBLE>();
        // SAFETY: `wFormatTag == WAVE_FORMAT_EXTENSIBLE` and `cbSize >= 22` guarantees extensible layout.
        unsafe { std::ptr::addr_of!((*ext_ptr).dwChannelMask).read_unaligned() }
    } else {
        default_channel_mask(channels)
    };
    (channels, mask)
}

const fn default_channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x0004, // SPEAKER_FRONT_CENTER
        2 => 0x0003, // SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT
        4 => 0x0033, // Quad
        6 => 0x003F, // 5.1
        8 => 0x063F, // 7.1
        _ => 0,
    }
}

fn build_48k_float_extensible(channels: u16, channel_mask: u32) -> WAVEFORMATEXTENSIBLE {
    let bits_per_sample: u16 = 32;
    let block_align = channels * (bits_per_sample / 8);
    let avg_bytes_per_sec = AI_SAMPLE_RATE * u32::from(block_align);

    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: AI_SAMPLE_RATE,
            nAvgBytesPerSec: avg_bytes_per_sec,
            nBlockAlign: block_align,
            wBitsPerSample: bits_per_sample,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: if channel_mask == 0 {
            default_channel_mask(channels)
        } else {
            channel_mask
        },
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

fn create_auto_reset_event() -> Result<OwnedHandle> {
    // SAFETY: Standard Win32 unnamed auto-reset event creation.
    let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
        .map_err(|e| map_win_err("CreateEventW(audio)", &e))?;
    Ok(OwnedHandle::new(handle))
}

fn set_status(slot: &RwLock<EngineStatus>, next: EngineStatus) {
    if let Ok(mut guard) = slot.write() {
        *guard = next;
    }
}
