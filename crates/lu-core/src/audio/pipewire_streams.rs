use std::io::Cursor;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use lu_protocol::audio::{LU_SPEAKER_EQ_NODE_NAME, LU_VIRTUAL_MIC_NODE_NAME};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::pod::Pod;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::utils::Direction;
use pw::stream::{StreamFlags, StreamListener, StreamRc, StreamState};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::audio::biquad::SmoothedStereoEqBank;
use crate::audio::mic_dsp::RtStudioMicDsp;
use crate::audio::param_block::AudioParamBlock;
use crate::audio::pipewire_graph::SharedGraphState;
use crate::audio::rvc_dsp::RvcRtEndpoint;
use crate::audio::spectrum::RealtimeSpectrumAnalyzer;

pub const GRAPH_RATE_HZ: u32 = 48_000;
const GRAPH_CHANNELS: u32 = 2;
const STRIDE_BYTES: usize = 8;
const MAX_QUANTUM_FRAMES: usize = 4_096;
const MAX_QUANTUM_SAMPLES: usize = MAX_QUANTUM_FRAMES * 2;
const STREAM_RING_SAMPLES: usize = 32_768;

pub(crate) struct SpeakerCaptureRtData {
    params: Arc<AudioParamBlock>,
    graph: Arc<SharedGraphState>,
    eq_bank: SmoothedStereoEqBank,
    applied_gen: u64,
    analyzer: RealtimeSpectrumAnalyzer,
    ring_tx: Producer<f32>,
    scratch: Box<[f32]>,
}

pub(crate) struct MicCaptureRtData {
    params: Arc<AudioParamBlock>,
    graph: Arc<SharedGraphState>,
    mic_dsp: RtStudioMicDsp,
    rvc_rt: Option<RvcRtEndpoint>,
    rvc_return_slot: Arc<Mutex<Option<RvcRtEndpoint>>>,
    vmic_tx: Option<Producer<f32>>,
    vmic_tx_return_slot: Arc<Mutex<Option<Producer<f32>>>>,
    analyzer: RealtimeSpectrumAnalyzer,
    sidetone_tx: Producer<f32>,
    scratch: Box<[f32]>,
}

impl Drop for MicCaptureRtData {
    fn drop(&mut self) {
        if let Some(ep) = self.rvc_rt.take()
            && let Ok(mut slot) = self.rvc_return_slot.lock()
        {
            *slot = Some(ep);
        }
        if let Some(tx) = self.vmic_tx.take()
            && let Ok(mut slot) = self.vmic_tx_return_slot.lock()
        {
            *slot = Some(tx);
        }
    }
}

pub(crate) struct RingOutputRtData {
    ring_rx: Consumer<f32>,
}

pub(crate) struct ActiveSpeakerStreams {
    _sink_listener: StreamListener<SpeakerCaptureRtData>,
    _sink_stream: StreamRc,
    _out_listener: StreamListener<RingOutputRtData>,
    _out_stream: StreamRc,
}

pub(crate) struct PersistentVirtualMicNode {
    _vmic_listener: StreamListener<RingOutputRtData>,
    pub(crate) vmic_stream: StreamRc,
    pub(crate) vmic_tx_slot: Arc<Mutex<Option<Producer<f32>>>>,
}

pub(crate) struct ActiveMicCaptureStreams {
    _cap_listener: StreamListener<MicCaptureRtData>,
    pub(crate) cap_stream: StreamRc,
    pub(crate) sidetone_stream: Option<(StreamListener<RingOutputRtData>, StreamRc)>,
    pub(crate) applied_target_source: Option<String>,
    pub(crate) applied_sidetone: bool,
    pub(crate) applied_sidetone_sink: Option<String>,
}

pub(crate) fn reclaim_vmic_node(slot: &mut Option<PersistentVirtualMicNode>) {
    if let Some(node) = slot.take() {
        let _ = node.vmic_stream.disconnect();
        drop(node);
    }
}

pub(crate) fn reclaim_mic_capture(slot: &mut Option<ActiveMicCaptureStreams>) {
    if let Some(active) = slot.take() {
        let _ = active.cap_stream.disconnect();
        if let Some((_, ref s)) = active.sidetone_stream {
            let _ = s.disconnect();
        }
        drop(active);
    }
}

pub(crate) fn build_speaker_eq_streams(
    core: &pw::core::CoreRc,
    params: &Arc<AudioParamBlock>,
    graph: &Arc<SharedGraphState>,
) -> Result<ActiveSpeakerStreams, pw::Error> {
    let (ring_tx, ring_rx) = RingBuffer::<f32>::new(STREAM_RING_SAMPLES);
    let pod_bytes = serialize_f32le_stereo_pod();

    let sink_props = properties! {
        "node.name" => LU_SPEAKER_EQ_NODE_NAME,
        "node.description" => "LU Studio Speaker EQ",
        "node.nick" => "LU Speaker EQ",
        "media.class" => "Audio/Sink",
        "media.type" => "Audio",
        "node.virtual" => "true",
        "node.link-group" => "lu.speaker_eq_chain",
        "filter.smart" => "true",
        "filter.smart.name" => "lu.speaker_eq",
        "audio.channels" => "2",
        "audio.position" => "[ FL FR ]",
    };

    let sink_stream = StreamRc::new(core.clone(), "LU Studio Speaker EQ", sink_props)?;

    let cap_data = SpeakerCaptureRtData {
        params: Arc::clone(params),
        graph: Arc::clone(graph),
        eq_bank: SmoothedStereoEqBank::new(GRAPH_RATE_HZ),
        applied_gen: 0,
        analyzer: RealtimeSpectrumAnalyzer::new(GRAPH_RATE_HZ),
        ring_tx,
        scratch: vec![0.0; MAX_QUANTUM_SAMPLES].into_boxed_slice(),
    };

    let sink_listener = sink_stream
        .add_local_listener_with_user_data(cap_data)
        .state_changed({
            let p = Arc::clone(params);
            move |_, _, old, new| {
                if old == StreamState::Streaming && matches!(new, StreamState::Error(_)) {
                    p.meters.xrun_count.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
        .process(process_speaker_eq_capture_rt)
        .register()?;

    let mut sink_params = [Pod::from_bytes(&pod_bytes).expect("valid SPA audio pod")];
    sink_stream.connect(
        Direction::Input,
        None,
        StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut sink_params,
    )?;

    let out_props = properties! {
        "node.name" => "lu.speaker_eq.output",
        "node.description" => "LU Speaker EQ Hardware Feed",
        "media.class" => "Stream/Output/Audio",
        "media.type" => "Audio",
        "media.category" => "Playback",
        "media.role" => "DSP",
        "node.link-group" => "lu.speaker_eq_chain",
        "node.linger" => "true",
        "audio.channels" => "2",
        "audio.position" => "[ FL FR ]",
    };

    let out_stream = StreamRc::new(core.clone(), "LU Speaker EQ Output", out_props)?;
    let out_listener = out_stream
        .add_local_listener_with_user_data(RingOutputRtData { ring_rx })
        .process(process_ring_output_rt)
        .register()?;

    let mut out_params = [Pod::from_bytes(&pod_bytes).expect("valid SPA audio pod")];
    out_stream.connect(
        Direction::Output,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut out_params,
    )?;

    Ok(ActiveSpeakerStreams {
        _sink_listener: sink_listener,
        _sink_stream: sink_stream,
        _out_listener: out_listener,
        _out_stream: out_stream,
    })
}

pub(crate) fn build_persistent_vmic_node(
    core: &pw::core::CoreRc,
) -> Result<PersistentVirtualMicNode, pw::Error> {
    let (vmic_tx, vmic_rx) = RingBuffer::<f32>::new(STREAM_RING_SAMPLES);
    let pod_bytes = serialize_f32le_stereo_pod();

    let vmic_stream = StreamRc::new(
        core.clone(),
        "LU Virtual Mic",
        properties! {
            "node.name" => LU_VIRTUAL_MIC_NODE_NAME,
            "node.description" => "LU Virtual Mic",
            "node.nick" => "LU Virtual Mic",
            "media.class" => "Audio/Source",
            "media.type" => "Audio",
            "node.virtual" => "true",
            "device.class" => "sound",
            "audio.channels" => "2",
            "audio.position" => "[ FL FR ]",
            "priority.session" => "1500",
        },
    )?;

    let vmic_listener = vmic_stream
        .add_local_listener_with_user_data(RingOutputRtData { ring_rx: vmic_rx })
        .process(process_ring_output_rt)
        .register()?;

    let mut vmic_params = [Pod::from_bytes(&pod_bytes).expect("valid SPA audio pod")];
    vmic_stream.connect(
        Direction::Output,
        None,
        StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut vmic_params,
    )?;

    Ok(PersistentVirtualMicNode {
        _vmic_listener: vmic_listener,
        vmic_stream,
        vmic_tx_slot: Arc::new(Mutex::new(Some(vmic_tx))),
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_mic_capture_streams(
    core: &pw::core::CoreRc,
    params: &Arc<AudioParamBlock>,
    graph: &Arc<SharedGraphState>,
    vmic_tx: Producer<f32>,
    vmic_tx_holder: Arc<Mutex<Option<Producer<f32>>>>,
    rvc_rt: RvcRtEndpoint,
    rvc_holder: Arc<Mutex<Option<RvcRtEndpoint>>>,
    target_source_node: Option<&str>,
    sidetone_enabled: bool,
    target_sink_node: Option<&str>,
) -> Result<ActiveMicCaptureStreams, (pw::Error, Producer<f32>, RvcRtEndpoint)> {
    let (side_tx, side_rx) = RingBuffer::<f32>::new(STREAM_RING_SAMPLES);
    let pod_bytes = serialize_f32le_stereo_pod();

    let mut cap_props = properties! {
        "node.name" => "lu.virtual_mic.capture",
        "node.description" => "LU Studio Mic Capture",
        "media.type" => "Audio",
        "media.category" => "Capture",
        "media.role" => "Communication",
        "audio.channels" => "2",
        "audio.position" => "[ FL FR ]",
    };
    if let Some(src) = target_source_node
        && !src.is_empty()
        && src != LU_VIRTUAL_MIC_NODE_NAME
    {
        cap_props.insert("target.object", src);
    }

    let cap_stream = match StreamRc::new(core.clone(), "LU Studio Mic Capture", cap_props) {
        Ok(s) => s,
        Err(e) => return Err((e, vmic_tx, rvc_rt)),
    };

    let cap_data = MicCaptureRtData {
        params: Arc::clone(params),
        graph: Arc::clone(graph),
        mic_dsp: RtStudioMicDsp::new(GRAPH_RATE_HZ),
        rvc_rt: Some(rvc_rt),
        rvc_return_slot: rvc_holder,
        vmic_tx: Some(vmic_tx),
        vmic_tx_return_slot: vmic_tx_holder,
        analyzer: RealtimeSpectrumAnalyzer::new(GRAPH_RATE_HZ),
        sidetone_tx: side_tx,
        scratch: vec![0.0; MAX_QUANTUM_SAMPLES].into_boxed_slice(),
    };

    let cap_listener = cap_stream
        .add_local_listener_with_user_data(cap_data)
        .process(process_mic_capture_rt)
        .register()
        .expect("register mic capture listener");

    let mut cap_params = [Pod::from_bytes(&pod_bytes).expect("valid SPA audio pod")];
    let _ = cap_stream.connect(
        Direction::Input,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut cap_params,
    );

    let sidetone_stream = if sidetone_enabled {
        build_sidetone_stream(core, side_rx, target_sink_node, &pod_bytes)
    } else {
        None
    };

    Ok(ActiveMicCaptureStreams {
        _cap_listener: cap_listener,
        cap_stream,
        sidetone_stream,
        applied_target_source: target_source_node.map(str::to_owned),
        applied_sidetone: sidetone_enabled,
        applied_sidetone_sink: sidetone_enabled
            .then(|| target_sink_node.map(str::to_owned))
            .flatten(),
    })
}

fn build_sidetone_stream(
    core: &pw::core::CoreRc,
    side_rx: Consumer<f32>,
    target_sink_node: Option<&str>,
    pod_bytes: &[u8],
) -> Option<(StreamListener<RingOutputRtData>, StreamRc)> {
    let mut st_props = properties! {
        "node.name" => "lu.virtual_mic.sidetone",
        "node.description" => "LU Mic Sidetone Monitor",
        "media.type" => "Audio",
        "media.category" => "Playback",
        "media.role" => "Communication",
        "audio.channels" => "2",
        "audio.position" => "[ FL FR ]",
    };
    if let Some(sink) = target_sink_node
        && !sink.is_empty()
    {
        st_props.insert("target.object", sink);
    }
    let st_s = StreamRc::new(core.clone(), "LU Mic Sidetone", st_props).ok()?;
    let st_l = st_s
        .add_local_listener_with_user_data(RingOutputRtData { ring_rx: side_rx })
        .process(process_ring_output_rt)
        .register()
        .ok()?;
    let mut st_p = [Pod::from_bytes(pod_bytes).expect("valid SPA audio pod")];
    let _ = st_s.connect(
        Direction::Output,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut st_p,
    );
    Some((st_l, st_s))
}

/// Hard Real-Time Speaker EQ capture callback (**0 allocations, 0 locks, 0 logging, 0 syscalls**).
fn process_speaker_eq_capture_rt(stream: &pw::stream::Stream, data: &mut SpeakerCaptureRtData) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let datas = buffer.datas_mut();
    if datas.is_empty() {
        return;
    }
    let plane = &mut datas[0];
    let valid_bytes = plane.chunk().size() as usize;
    let chunk_stride = usize::try_from(plane.chunk().stride()).unwrap_or(STRIDE_BYTES);
    let Some(raw_bytes) = plane.data() else {
        return;
    };
    let byte_len = valid_bytes.min(raw_bytes.len());
    let sample_count = if chunk_stride == 4 {
        let frames = (byte_len / 4).min(MAX_QUANTUM_FRAMES);
        if frames == 0 {
            return;
        }
        for (i, ch) in raw_bytes[..frames * 4].chunks_exact(4).enumerate() {
            let s = f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
            data.scratch[i * 2] = s;
            data.scratch[i * 2 + 1] = s;
        }
        frames * 2
    } else {
        let frames = (byte_len / STRIDE_BYTES).min(MAX_QUANTUM_FRAMES);
        if frames == 0 {
            return;
        }
        let sc = frames * 2;
        unpack_f32le(&raw_bytes[..sc * 4], &mut data.scratch[..sc]);
        sc
    };

    let cur_gen = data.params.speaker.generation.load(Ordering::Acquire);
    if cur_gen != data.applied_gen {
        data.applied_gen = cur_gen;
        let enabled = data.params.speaker.master_enabled.load(Ordering::Relaxed)
            && data.params.speaker.profile_enabled.load(Ordering::Relaxed);
        let bands = data.params.speaker.snapshot_bands();
        data.eq_bank.update_targets(
            enabled,
            data.params.speaker.preamp_db.load(Ordering::Relaxed),
            data.params.speaker.bass_boost_db.load(Ordering::Relaxed),
            data.params.speaker.clarity_db.load(Ordering::Relaxed),
            &bands,
            data.params.speaker.soft_limiter.load(Ordering::Relaxed),
        );
    }

    let slice = &mut data.scratch[..sample_count];
    let (pk_l, pk_r) = data.eq_bank.process_interleaved_stereo(slice);
    data.params
        .meters
        .speaker_peak_l
        .store(pk_l, Ordering::Relaxed);
    data.params
        .meters
        .speaker_peak_r
        .store(pk_r, Ordering::Relaxed);

    if data.params.meters.observer_count.load(Ordering::Relaxed) > 0 {
        data.analyzer.ingest_interleaved_stereo(slice);
        let bins = data.analyzer.snapshot_db();
        for (slot, &val) in data.graph.speaker_spectrum_db.iter().zip(&bins) {
            slot.store(val, Ordering::Relaxed);
        }
    }

    push_bounded_ring(&mut data.ring_tx, slice);
}

/// Hard Real-Time Studio Mic + RVC SPSC capture callback (**0 allocations, 0 locks, 0 logging, 0 syscalls**).
fn process_mic_capture_rt(stream: &pw::stream::Stream, data: &mut MicCaptureRtData) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let datas = buffer.datas_mut();
    if datas.is_empty() {
        return;
    }
    let plane = &mut datas[0];
    let valid_bytes = plane.chunk().size() as usize;
    let chunk_stride = usize::try_from(plane.chunk().stride()).unwrap_or(STRIDE_BYTES);
    let Some(raw_bytes) = plane.data() else {
        return;
    };
    let byte_len = valid_bytes.min(raw_bytes.len());
    let sample_count = if chunk_stride == 4 {
        let frames = (byte_len / 4).min(MAX_QUANTUM_FRAMES);
        if frames == 0 {
            return;
        }
        for (i, ch) in raw_bytes[..frames * 4].chunks_exact(4).enumerate() {
            let s = f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
            data.scratch[i * 2] = s;
            data.scratch[i * 2 + 1] = s;
        }
        frames * 2
    } else {
        let frames = (byte_len / STRIDE_BYTES).min(MAX_QUANTUM_FRAMES);
        if frames == 0 {
            return;
        }
        let sc = frames * 2;
        unpack_f32le(&raw_bytes[..sc * 4], &mut data.scratch[..sc]);
        sc
    };

    let slice = &mut data.scratch[..sample_count];
    data.mic_dsp
        .process_interleaved_stereo(slice, &data.params.mic, &data.params.meters);

    let rvc_on = data.params.mic.rvc_active.load(Ordering::Acquire);
    if let Some(ref mut rvc) = data.rvc_rt {
        rvc.process_rt_stereo_inplace(slice, rvc_on);
    }

    if data.params.meters.observer_count.load(Ordering::Relaxed) > 0 {
        data.analyzer.ingest_interleaved_stereo(slice);
        let bins = data.analyzer.snapshot_db();
        for (slot, &val) in data.graph.mic_spectrum_db.iter().zip(&bins) {
            slot.store(val, Ordering::Relaxed);
        }
    }

    if let Some(ref mut vmic_tx) = data.vmic_tx {
        push_bounded_ring(vmic_tx, slice);
    }
    if data
        .params
        .mic
        .sidetone_monitor_enabled
        .load(Ordering::Relaxed)
    {
        push_bounded_ring(&mut data.sidetone_tx, slice);
    }
}

/// Hard Real-Time Output stream callback (`lu.virtual_mic`, `lu.speaker_eq.output`, sidetone).
/// **0 allocations, 0 locks, 0 logging, 0 syscalls**.
fn process_ring_output_rt(stream: &pw::stream::Stream, data: &mut RingOutputRtData) {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let req_frames = usize::try_from(buffer.requested()).unwrap_or(0);
    let datas = buffer.datas_mut();
    if datas.is_empty() {
        return;
    }
    let plane = &mut datas[0];
    let n_frames = if let Some(out_bytes) = plane.data() {
        let max_frames = (out_bytes.len() / STRIDE_BYTES).min(MAX_QUANTUM_FRAMES);
        let target_frames = if req_frames > 0 {
            req_frames.min(max_frames)
        } else {
            512.min(max_frames)
        };
        let target_samples = target_frames * 2;

        let queued = data.ring_rx.slots();
        let max_backlog = (target_samples * 4).max(2_048);
        if queued > max_backlog
            && let Ok(drop_chunk) = data.ring_rx.read_chunk(queued - target_samples * 2)
        {
            drop_chunk.commit_all();
        }

        for i in 0..target_samples {
            let s = data.ring_rx.pop().unwrap_or(0.0);
            let b = s.to_le_bytes();
            let base = i * 4;
            out_bytes[base..base + 4].copy_from_slice(&b);
        }
        target_frames
    } else {
        0
    };

    let chunk = plane.chunk_mut();
    *chunk.offset_mut() = 0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    {
        *chunk.stride_mut() = STRIDE_BYTES as i32;
        *chunk.size_mut() = (n_frames * STRIDE_BYTES) as u32;
    }
}

#[inline]
fn unpack_f32le(src_bytes: &[u8], dst_floats: &mut [f32]) {
    for (slot, chunk) in dst_floats.iter_mut().zip(src_bytes.chunks_exact(4)) {
        *slot = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
}

#[inline]
fn push_bounded_ring(tx: &mut Producer<f32>, samples: &[f32]) {
    for &s in samples {
        if tx.is_full() {
            break;
        }
        let _ = tx.push(s);
    }
}

fn serialize_f32le_stereo_pod() -> Vec<u8> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(GRAPH_RATE_HZ);
    info.set_channels(GRAPH_CHANNELS);
    let mut pos = [0_u32; spa::param::audio::MAX_CHANNELS];
    pos[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    pos[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(pos);

    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    PodSerializer::serialize(Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .expect("serialize SPA AudioInfoRaw")
        .0
        .into_inner()
}
