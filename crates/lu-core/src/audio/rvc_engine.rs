use std::env;
use std::ffi::{CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lu_protocol::audio::{
    RvcExecutionProviderKind, RvcModelInfo, RvcRuntimeStatus, RvcStreamingMethod, RvcVoiceConfig,
};
use lu_protocol::error::{LuError, LuErrorCode};
use ort::execution_providers::{
    CPUExecutionProvider, CUDAExecutionProvider, MIGraphXExecutionProvider,
    OpenVINOExecutionProvider, ROCmExecutionProvider,
};
use ort::session::Session;
use ort::value::Tensor;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::audio::param_block::AtomicF32;
pub use crate::audio::rvc_dsp::{
    HOP_SAMPLES_48K, RT_RING_CAPACITY_SAMPLES, RvcNeuralBackend, RvcRtEndpoint,
    RvcStreamDspProcessor,
};
use crate::xdg::LuPaths;

/// Live `ort` ONNX Runtime RVC v2 backend (lazily constructed, dropped cleanly when AI Voice turns OFF).
struct OrtRvcBackend {
    rvc_session: Session,
    contentvec_session: Option<Session>,
    provider_name: String,
}

impl OrtRvcBackend {
    fn load(
        paths: &LuPaths,
        model: &RvcModelInfo,
        pref: RvcExecutionProviderKind,
    ) -> Result<Self, LuError> {
        let dylib = probe_compatible_onnxruntime_dylib().ok_or_else(|| {
            LuError::with_hint(
                LuErrorCode::NotFound,
                "Compatible libonnxruntime.so (v1.22+) was not found on this system.",
                "Install ONNX Runtime (e.g. 'sudo pacman -S onnxruntime-opt-rocm' or 'onnxruntime-cpu') or set ORT_DYLIB_PATH.",
            )
        })?;

        let _ = ort::init_from(dylib.display().to_string()).commit();
        let cache_dir = paths.onnx_cache_dir();
        let _ = fs::create_dir_all(&cache_dir);

        let (rvc_session, provider_name) =
            build_ort_session(Path::new(&model.rvc_onnx_path), pref, &cache_dir)?;

        let contentvec_session = if let Some(ref cv_path) = model.contentvec_onnx_path {
            let (s, _) = build_ort_session(Path::new(cv_path), pref, &cache_dir)?;
            Some(s)
        } else {
            None
        };

        Ok(Self {
            rvc_session,
            contentvec_session,
            provider_name,
        })
    }
}

impl RvcNeuralBackend for OrtRvcBackend {
    fn provider_label(&self) -> &str {
        &self.provider_name
    }

    fn infer_window_48k(
        &mut self,
        context_16k: &[f32],
        input_win_48k: &[f32],
        f0_hz: f32,
        pitch_shift_semitones: f32,
        out_48k: &mut [f32],
    ) -> Result<(), String> {
        let shifted_f0 = if f0_hz > 40.0 {
            f0_hz * 2.0_f32.powf(pitch_shift_semitones / 12.0)
        } else {
            0.0
        };

        let mut extracted_feats: Option<(Vec<usize>, Vec<f32>)> = None;
        if let Some(ref mut cv) = self.contentvec_session {
            let audio_tensor = Tensor::from_array((
                [1_usize, context_16k.len()],
                context_16k.to_vec().into_boxed_slice(),
            ))
            .map_err(|e| format!("ContentVec tensor build error: {e}"))?;
            let cv_out = cv
                .run(ort::inputs![audio_tensor])
                .map_err(|e| format!("ContentVec run error: {e}"))?;
            if let Some((_, val)) = cv_out.iter().next()
                && let Ok((shape, slice)) = val.try_extract_tensor::<f32>()
            {
                let dims: Vec<usize> = shape
                    .iter()
                    .map(|&d| usize::try_from(d.max(1)).unwrap_or(1))
                    .collect();
                extracted_feats = Some((dims, slice.to_vec()));
            }
        }

        if self.rvc_session.inputs.len() == 1 {
            let wav_in = Tensor::from_array((
                [1_usize, input_win_48k.len()],
                input_win_48k.to_vec().into_boxed_slice(),
            ))
            .map_err(|e| e.to_string())?;
            let outputs = self
                .rvc_session
                .run(ort::inputs![wav_in])
                .map_err(|e| format!("RVC ONNX inference failed: {e}"))?;
            copy_first_f32_output(&outputs, out_48k)?;
            return Ok(());
        }

        let (feat_dims, feat_data) = extracted_feats.unwrap_or_else(|| {
            let frames = (context_16k.len() / 320).max(1);
            (vec![1, frames, 768], vec![0.0_f32; frames * 768])
        });
        let frames = *feat_dims.get(1).unwrap_or(&1);
        let feat_tensor = Tensor::from_array((feat_dims, feat_data.into_boxed_slice()))
            .map_err(|e| e.to_string())?;
        let p_len = Tensor::from_array((
            [1_usize],
            vec![i64::try_from(frames).unwrap_or(1)].into_boxed_slice(),
        ))
        .map_err(|e| e.to_string())?;
        let pitch_q: i64 = if shifted_f0 > 40.0 {
            #[allow(clippy::cast_possible_truncation)]
            let q = (12.0 * (shifted_f0 / 50.0).log2() * 4.0)
                .round()
                .clamp(1.0, 255.0) as i64;
            q
        } else {
            0
        };
        let pitch_i64 =
            Tensor::from_array(([1_usize, frames], vec![pitch_q; frames].into_boxed_slice()))
                .map_err(|e| e.to_string())?;
        let pitchf = Tensor::from_array((
            [1_usize, frames],
            vec![shifted_f0; frames].into_boxed_slice(),
        ))
        .map_err(|e| e.to_string())?;
        let sid = Tensor::from_array(([1_usize], vec![0_i64].into_boxed_slice()))
            .map_err(|e| e.to_string())?;
        let rnd = Tensor::from_array((
            [1_usize, 192, frames],
            vec![0.15_f32; 192 * frames].into_boxed_slice(),
        ))
        .map_err(|e| e.to_string())?;

        let outputs = match self.rvc_session.inputs.len() {
            6 => self.rvc_session.run(ort::inputs![
                feat_tensor,
                p_len,
                pitch_i64,
                pitchf,
                sid,
                rnd
            ]),
            5 => self
                .rvc_session
                .run(ort::inputs![feat_tensor, p_len, pitch_i64, pitchf, sid]),
            _ => self.rvc_session.run(ort::inputs![feat_tensor]),
        }
        .map_err(|e| format!("RVC v2 ONNX run failed: {e}"))?;

        copy_first_f32_output(&outputs, out_48k)
    }
}

fn copy_first_f32_output(
    outputs: &ort::session::SessionOutputs<'_>,
    out_48k: &mut [f32],
) -> Result<(), String> {
    let (_, first) = outputs
        .iter()
        .next()
        .ok_or_else(|| "RVC ONNX graph returned zero output tensors".to_owned())?;
    let (_, slice) = first
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("Expected f32 audio output tensor: {e}"))?;
    out_48k.fill(0.0);
    let tail = slice.len().saturating_sub(out_48k.len());
    let src = &slice[tail..];
    let n = src.len().min(out_48k.len());
    out_48k[..n].copy_from_slice(&src[..n]);
    Ok(())
}

fn build_ort_session(
    model_path: &Path,
    pref: RvcExecutionProviderKind,
    _cache_dir: &Path,
) -> Result<(Session, String), LuError> {
    if !model_path.is_file() {
        return Err(LuError::new(
            LuErrorCode::NotFound,
            format!("ONNX model file not found: {}", model_path.display()),
        ));
    }

    let mut builder = Session::builder().map_err(|e| {
        LuError::new(
            LuErrorCode::Internal,
            format!("Failed initializing ONNX Runtime session builder: {e}"),
        )
    })?;

    let provider_label = match pref {
        RvcExecutionProviderKind::Rocm => {
            builder = builder
                .with_execution_providers([
                    ROCmExecutionProvider::default().build(),
                    CPUExecutionProvider::default().build(),
                ])
                .map_err(|e| LuError::new(LuErrorCode::Internal, e.to_string()))?;
            "ROCm (AMD GPU)"
        }
        RvcExecutionProviderKind::MiGraphX => {
            builder = builder
                .with_execution_providers([
                    MIGraphXExecutionProvider::default().build(),
                    CPUExecutionProvider::default().build(),
                ])
                .map_err(|e| LuError::new(LuErrorCode::Internal, e.to_string()))?;
            "MIGraphX (AMD GPU)"
        }
        RvcExecutionProviderKind::Cuda => {
            builder = builder
                .with_execution_providers([
                    CUDAExecutionProvider::default().build(),
                    CPUExecutionProvider::default().build(),
                ])
                .map_err(|e| LuError::new(LuErrorCode::Internal, e.to_string()))?;
            "CUDA (NVIDIA GPU)"
        }
        RvcExecutionProviderKind::OpenVino => {
            builder = builder
                .with_execution_providers([
                    OpenVINOExecutionProvider::default().build(),
                    CPUExecutionProvider::default().build(),
                ])
                .map_err(|e| LuError::new(LuErrorCode::Internal, e.to_string()))?;
            "OpenVINO"
        }
        RvcExecutionProviderKind::Cpu => {
            builder = builder
                .with_execution_providers([CPUExecutionProvider::default().build()])
                .map_err(|e| LuError::new(LuErrorCode::Internal, e.to_string()))?;
            "CPU (AVX2/AVX-512)"
        }
        RvcExecutionProviderKind::Auto => {
            builder = builder
                .with_execution_providers([
                    ROCmExecutionProvider::default().build(),
                    MIGraphXExecutionProvider::default().build(),
                    CUDAExecutionProvider::default().build(),
                    OpenVINOExecutionProvider::default().build(),
                    CPUExecutionProvider::default().build(),
                ])
                .map_err(|e| LuError::new(LuErrorCode::Internal, e.to_string()))?;
            "Auto (ROCm/MIGraphX/CUDA/OpenVINO/CPU)"
        }
    };

    let session = builder.commit_from_file(model_path).map_err(|e| {
        LuError::new(
            LuErrorCode::Internal,
            format!("Failed loading ONNX model {}: {e}", model_path.display()),
        )
    })?;

    Ok((session, provider_label.to_owned()))
}

/// Safely probes whether a compatible `libonnxruntime.so` (`1.22+`) exists on disk without panicking.
#[must_use]
pub fn probe_compatible_onnxruntime_dylib() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(env_p) = env::var("ORT_DYLIB_PATH")
        && !env_p.trim().is_empty()
    {
        candidates.push(PathBuf::from(env_p));
    }
    candidates.extend([
        PathBuf::from("/usr/lib/libonnxruntime.so"),
        PathBuf::from("/usr/lib64/libonnxruntime.so"),
        PathBuf::from("/opt/rocm/lib/libonnxruntime.so"),
        PathBuf::from("/usr/local/lib/libonnxruntime.so"),
    ]);
    if let Some(home) = env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/lib/lu/libonnxruntime.so"));
    }

    for path in candidates {
        if !path.is_file() {
            continue;
        }
        let Ok(c_path) = CString::new(path.to_string_lossy().as_bytes()) else {
            continue;
        };
        // SAFETY: `c_path` is a NUL-terminated path; handle is closed immediately via `dlclose`.
        let ok = unsafe {
            let handle = libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if handle.is_null() {
                false
            } else {
                let sym = libc::dlsym(handle, c"OrtGetApiBase".as_ptr());
                let valid = if sym.is_null() {
                    false
                } else {
                    let getter: unsafe extern "C" fn() -> *const ort::sys::OrtApiBase =
                        std::mem::transmute(sym);
                    let base = getter();
                    if base.is_null() {
                        false
                    } else {
                        let ver_ptr = ((*base).GetVersionString)();
                        let ver = CStr::from_ptr(ver_ptr).to_string_lossy();
                        let minor = ver
                            .split('.')
                            .nth(1)
                            .and_then(|s| s.parse::<u32>().ok())
                            .unwrap_or(0);
                        minor >= ort::MINOR_VERSION
                    }
                };
                libc::dlclose(handle);
                valid
            }
        };
        if ok {
            return Some(path);
        }
    }
    None
}

/// Discovers local `.onnx` RVC v2 voice models inside `$XDG_DATA_HOME/lu/models/rvc/`.
#[must_use]
pub fn discover_rvc_models(paths: &LuPaths) -> Vec<RvcModelInfo> {
    let dir = paths.rvc_models_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let shared_cv = ["contentvec.onnx", "hubert_base.onnx"]
        .into_iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
        .map(|p| p.display().to_string());

    let mut models = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(ext) = p.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("onnx") {
            continue;
        }
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem.eq_ignore_ascii_case("contentvec") || stem.eq_ignore_ascii_case("hubert_base") {
            continue;
        }
        let size_bytes = entry.metadata().map_or(0, |m| m.len());
        models.push(RvcModelInfo {
            id: stem.to_owned(),
            display_name: stem.replace(['_', '-'], " "),
            rvc_onnx_path: p.display().to_string(),
            contentvec_onnx_path: shared_cv.clone(),
            sample_rate_hz: 48_000,
            size_bytes,
        });
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models
}

struct WorkerMetrics {
    session_loaded: AtomicBool,
    frames_processed: AtomicU64,
    last_inference_ms: AtomicF32,
    active_provider: Mutex<Option<String>>,
    active_model_id: Mutex<Option<String>>,
    last_error: Mutex<Option<String>>,
    method_code: AtomicU32,
}

impl Default for WorkerMetrics {
    fn default() -> Self {
        Self {
            session_loaded: AtomicBool::new(false),
            frames_processed: AtomicU64::new(0),
            last_inference_ms: AtomicF32::new(0.0),
            active_provider: Mutex::new(None),
            active_model_id: Mutex::new(None),
            last_error: Mutex::new(None),
            method_code: AtomicU32::new(2),
        }
    }
}

/// Lifecycle supervisor for `lud-rvc` (creates the RT `rtrb` bridge once and lazily spawns/reclaims ONNX sessions).
pub struct RvcSupervisor {
    from_rt_rx: Arc<Mutex<Option<Consumer<f32>>>>,
    to_rt_tx: Arc<Mutex<Option<Producer<f32>>>>,
    worker: Mutex<Option<(Arc<AtomicBool>, JoinHandle<()>)>>,
    metrics: Arc<WorkerMetrics>,
}

impl RvcSupervisor {
    #[must_use]
    pub fn new_pair() -> (Self, RvcRtEndpoint) {
        let (in_tx, in_rx) = RingBuffer::<f32>::new(RT_RING_CAPACITY_SAMPLES);
        let (out_tx, out_rx) = RingBuffer::<f32>::new(RT_RING_CAPACITY_SAMPLES);
        let rt_ep = RvcRtEndpoint {
            to_worker_tx: in_tx,
            from_worker_rx: out_rx,
            wet_mix: 0.0,
        };
        let sup = Self {
            from_rt_rx: Arc::new(Mutex::new(Some(in_rx))),
            to_rt_tx: Arc::new(Mutex::new(Some(out_tx))),
            worker: Mutex::new(None),
            metrics: Arc::new(WorkerMetrics::default()),
        };
        (sup, rt_ep)
    }

    #[allow(clippy::too_many_lines)]
    pub fn enable(
        &self,
        paths: &LuPaths,
        cfg: &RvcVoiceConfig,
        rvc_active_flag: &AtomicBool,
    ) -> Result<RvcRuntimeStatus, LuError> {
        self.disable(rvc_active_flag);

        let model_id = cfg.model_id.as_deref().ok_or_else(|| {
            LuError::new(
                LuErrorCode::InvalidRequest,
                "RVC model_id is required to enable AI Voice",
            )
        })?;
        let models = discover_rvc_models(paths);
        let model = models
            .into_iter()
            .find(|m| m.id == model_id)
            .ok_or_else(|| {
                LuError::with_hint(
                    LuErrorCode::NotFound,
                    format!(
                        "RVC ONNX voice model '{model_id}' not found in {}",
                        paths.rvc_models_dir().display()
                    ),
                    format!(
                        "Place <voice>.onnx (and optional contentvec.onnx) inside {}.",
                        paths.rvc_models_dir().display()
                    ),
                )
            })?;

        let backend = OrtRvcBackend::load(paths, &model, cfg.preferred_provider)?;
        let provider_label = backend.provider_label().to_owned();

        let mut rx = self
            .from_rt_rx
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .ok_or_else(|| LuError::new(LuErrorCode::Internal, "RVC input ring unavailable"))?;
        let mut tx = self
            .to_rt_tx
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .ok_or_else(|| LuError::new(LuErrorCode::Internal, "RVC output ring unavailable"))?;

        if let Ok(c) = rx.read_chunk(rx.slots()) {
            c.commit_all();
        }

        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let metrics = Arc::clone(&self.metrics);
        let rx_ret_cl = Arc::clone(&self.from_rt_rx);
        let tx_ret_cl = Arc::clone(&self.to_rt_tx);

        metrics.session_loaded.store(true, Ordering::Release);
        metrics
            .method_code
            .store(encode_method(cfg.method), Ordering::Release);
        if let Ok(mut g) = metrics.active_provider.lock() {
            *g = Some(provider_label);
        }
        if let Ok(mut g) = metrics.active_model_id.lock() {
            *g = Some(model.id.clone());
        }
        if let Ok(mut g) = metrics.last_error.lock() {
            *g = None;
        }

        let method = cfg.method;
        let pitch_st = cfg.pitch_shift_semitones;
        let sib_mix = cfg.sibilant_high_freq_mix_pct;

        let handle = thread::Builder::new()
            .name("lud-rvc".to_owned())
            .spawn(move || {
                let mut backend = backend;
                let mut dsp = RvcStreamDspProcessor::new(method, pitch_st, sib_mix);
                let mut pull_buf = Vec::with_capacity(2_048);
                let mut out_buf = Vec::with_capacity(HOP_SAMPLES_48K * 2);

                while !thread_stop.load(Ordering::Acquire) {
                    let avail = rx.slots().min(2_048);
                    if avail == 0 {
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    pull_buf.clear();
                    for _ in 0..avail {
                        if let Ok(s) = rx.pop() {
                            pull_buf.push(s);
                        }
                    }
                    out_buf.clear();
                    let t0 = Instant::now();
                    match dsp.push_and_process(&mut backend, &pull_buf, &mut out_buf) {
                        Ok(hops) if hops > 0 => {
                            #[allow(clippy::cast_precision_loss)]
                            let ms = t0.elapsed().as_secs_f32() * 1_000.0;
                            metrics.last_inference_ms.store(ms, Ordering::Relaxed);
                            metrics
                                .frames_processed
                                .fetch_add(out_buf.len() as u64, Ordering::Relaxed);
                            for &s in &out_buf {
                                let _ = tx.push(s);
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            if let Ok(mut e) = metrics.last_error.lock() {
                                *e = Some(err);
                            }
                            break;
                        }
                    }
                }

                drop(backend);
                drop(dsp);
                if let Ok(mut r) = rx_ret_cl.lock() {
                    *r = Some(rx);
                }
                if let Ok(mut t) = tx_ret_cl.lock() {
                    *t = Some(tx);
                }
            })
            .map_err(|e| {
                LuError::new(
                    LuErrorCode::Internal,
                    format!("Failed spawning lud-rvc: {e}"),
                )
            })?;

        rvc_active_flag.store(true, Ordering::Release);
        if let Ok(mut w) = self.worker.lock() {
            *w = Some((stop, handle));
        }

        Ok(self.status(cfg))
    }

    pub fn disable(&self, rvc_active_flag: &AtomicBool) {
        rvc_active_flag.store(false, Ordering::Release);
        if let Ok(mut w) = self.worker.lock()
            && let Some((stop, handle)) = w.take()
        {
            stop.store(true, Ordering::Release);
            let _ = handle.join();
        }
        self.metrics.session_loaded.store(false, Ordering::Release);
        if let Ok(mut g) = self.metrics.active_provider.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.metrics.active_model_id.lock() {
            *g = None;
        }
        // SAFETY: `malloc_trim(0)` asks glibc allocator to release freed ONNX Runtime heap arenas back to the OS.
        unsafe {
            let _ = libc::malloc_trim(0);
        }
    }

    #[must_use]
    pub fn status(&self, cfg: &RvcVoiceConfig) -> RvcRuntimeStatus {
        let dylib = probe_compatible_onnxruntime_dylib();
        let loaded = self.metrics.session_loaded.load(Ordering::Acquire);
        RvcRuntimeStatus {
            enabled: cfg.enabled && loaded,
            session_loaded: loaded,
            onnx_runtime_available: dylib.is_some(),
            onnx_dylib_path: dylib.map(|p| p.display().to_string()),
            active_provider: self
                .metrics
                .active_provider
                .lock()
                .ok()
                .and_then(|g| g.clone()),
            active_model_id: self
                .metrics
                .active_model_id
                .lock()
                .ok()
                .and_then(|g| g.clone()),
            method: cfg.method,
            nominal_latency_ms: cfg.method.nominal_latency_ms(),
            last_inference_ms: self.metrics.last_inference_ms.load(Ordering::Relaxed),
            frames_processed: self.metrics.frames_processed.load(Ordering::Relaxed),
            last_error: self.metrics.last_error.lock().ok().and_then(|g| g.clone()),
        }
    }
}

const fn encode_method(m: RvcStreamingMethod) -> u32 {
    match m {
        RvcStreamingMethod::MethodAFastCausalSola => 0,
        RvcStreamingMethod::MethodBLookaheadHd => 1,
        RvcStreamingMethod::MethodCConsonantPreserving => 2,
    }
}
