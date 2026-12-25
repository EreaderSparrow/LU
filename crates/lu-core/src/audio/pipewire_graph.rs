use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use lu_protocol::audio::{
    AudioDeviceInfo, AudioDeviceKind, LU_SPEAKER_EQ_NODE_NAME, LU_VIRTUAL_MIC_NODE_NAME,
};
use pipewire as pw;
use pw::metadata::Metadata;
use pw::proxy::Listener;
use pw::types::ObjectType;

use crate::audio::param_block::{AtomicF32, AudioParamBlock};
use crate::audio::pipewire_streams::{
    ActiveMicCaptureStreams, ActiveSpeakerStreams, GRAPH_RATE_HZ, PersistentVirtualMicNode,
    build_mic_capture_streams, build_persistent_vmic_node, build_speaker_eq_streams,
    reclaim_mic_capture, reclaim_vmic_node,
};
use crate::audio::rvc_dsp::RvcRtEndpoint;

#[derive(Debug, Clone)]
pub enum PwControlCmd {
    ReconfigureStreams {
        speaker_eq_enabled: bool,
        target_sink_node: Option<String>,
        virtual_mic_enabled: bool,
        sidetone_enabled: bool,
        target_source_node: Option<String>,
    },
    SelectHardwareDefaultSink {
        sink_node_name: String,
    },
    Shutdown,
}

#[derive(Default)]
pub struct SharedGraphState {
    pub connected: AtomicBool,
    pub speaker_eq_active: AtomicBool,
    pub virtual_mic_registered: AtomicBool,
    pub sidetone_active: AtomicBool,
    pub vcam_pw_link_active: AtomicBool,
    pub vcam_change_cb: Mutex<Option<HotplugNotifyFn>>,
    pub devices: Mutex<Vec<AudioDeviceInfo>>,
    pub default_sink_name: Mutex<Option<String>>,
    pub default_source_name: Mutex<Option<String>>,
    pub speaker_spectrum_db: [AtomicF32; 32],
    pub mic_spectrum_db: [AtomicF32; 32],
    pub last_error: Mutex<Option<String>>,
}

impl SharedGraphState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            connected: AtomicBool::new(false),
            speaker_eq_active: AtomicBool::new(false),
            virtual_mic_registered: AtomicBool::new(false),
            sidetone_active: AtomicBool::new(false),
            vcam_pw_link_active: AtomicBool::new(false),
            vcam_change_cb: Mutex::new(None),
            devices: Mutex::new(Vec::new()),
            default_sink_name: Mutex::new(None),
            default_source_name: Mutex::new(None),
            speaker_spectrum_db: std::array::from_fn(|_| AtomicF32::new(-96.0)),
            mic_spectrum_db: std::array::from_fn(|_| AtomicF32::new(-96.0)),
            last_error: Mutex::new(None),
        }
    }

    pub fn set_vcam_change_callback(&self, cb: HotplugNotifyFn) {
        if let Ok(mut g) = self.vcam_change_cb.lock() {
            *g = Some(cb);
        }
    }

    fn update_vcam_link_active(&self, active: bool) {
        if self.vcam_pw_link_active.swap(active, Ordering::AcqRel) != active
            && let Ok(g) = self.vcam_change_cb.lock()
            && let Some(ref cb) = *g
        {
            cb();
        }
    }

    #[must_use]
    pub fn snapshot_speaker_bins(&self) -> [f32; 32] {
        std::array::from_fn(|i| self.speaker_spectrum_db[i].load(Ordering::Relaxed))
    }

    #[must_use]
    pub fn snapshot_mic_bins(&self) -> [f32; 32] {
        std::array::from_fn(|i| self.mic_spectrum_db[i].load(Ordering::Relaxed))
    }
}

/// Callback invoked off the RT thread whenever `WirePlumber` changes the default hardware sink/source.
pub type HotplugNotifyFn = Arc<dyn Fn() + Send + Sync + 'static>;

pub struct PipeWireSessionHandle {
    cmd_tx: pw::channel::Sender<PwControlCmd>,
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
    pub graph: Arc<SharedGraphState>,
}

impl PipeWireSessionHandle {
    #[must_use]
    pub fn spawn(
        params: Arc<AudioParamBlock>,
        rvc_rt: RvcRtEndpoint,
        initial_cmd: PwControlCmd,
        on_hotplug: HotplugNotifyFn,
    ) -> Self {
        let (cmd_tx, cmd_rx) = pw::channel::channel::<PwControlCmd>();
        let graph = Arc::new(SharedGraphState::new());
        let graph_cl = Arc::clone(&graph);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_cl = Arc::clone(&stop_flag);

        let _ = cmd_tx.send(initial_cmd);

        let join_handle = thread::Builder::new()
            .name("lud-pw".to_owned())
            .spawn(move || {
                run_pw_thread_loop(cmd_rx, &params, rvc_rt, &graph_cl, &stop_cl, &on_hotplug);
            })
            .ok();

        Self {
            cmd_tx,
            stop_flag,
            join_handle,
            graph,
        }
    }

    pub fn send_command(&self, cmd: PwControlCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn shutdown(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(PwControlCmd::Shutdown);
        if let Some(h) = self.join_handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for PipeWireSessionHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

type BoundMetadataPair = (Rc<Metadata>, Box<dyn Listener>);

struct LocalRegistryTracker {
    nodes: HashMap<u32, AudioDeviceInfo>,
    playback_streams: HashSet<u32>,
    loopback_video_nodes: HashSet<u32>,
    video_links_out_node: HashMap<u32, u32>,
    metadata_proxies: HashMap<u32, BoundMetadataPair>,
    default_sink: Option<String>,
    default_source: Option<String>,
}

impl LocalRegistryTracker {
    fn sync_vcam_links(&self, shared: &SharedGraphState) {
        let active = self
            .video_links_out_node
            .values()
            .any(|out_node| self.loopback_video_nodes.contains(out_node));
        shared.update_vcam_link_active(active);
    }

    fn set_hardware_default_sink(&self, sink_node_name: &str) {
        if sink_node_name == LU_SPEAKER_EQ_NODE_NAME {
            return;
        }
        let json_val = format!("{{\"name\":\"{sink_node_name}\"}}");
        for (meta, _) in self.metadata_proxies.values() {
            meta.set_property(
                0,
                "default.configured.audio.sink",
                Some("Spa:String:JSON"),
                Some(&json_val),
            );
        }
    }

    /// Ensures active app playback streams follow the default target (and clears any sticky pins)
    /// so `WirePlumber`'s targetless Smart Filter (`lu.speaker_eq`) transparently intercepts them
    /// while keeping the physical hardware sink as `default.audio.sink` for OS volume keys & tray UI.
    fn clear_playback_stream_pins(&self) {
        for (meta, _) in self.metadata_proxies.values() {
            for &stream_id in &self.playback_streams {
                meta.set_property(stream_id, "target.object", None, None);
                meta.set_property(stream_id, "target.node", Some("Spa:Id"), Some("-1"));
            }
        }
    }

    fn sync_to_shared(&self, shared: &SharedGraphState) {
        let mut list: Vec<AudioDeviceInfo> = self.nodes.values().cloned().collect();
        for dev in &mut list {
            dev.is_default = match dev.kind {
                AudioDeviceKind::OutputSink => {
                    self.default_sink.as_deref() == Some(dev.node_name.as_str())
                }
                AudioDeviceKind::InputSource => {
                    self.default_source.as_deref() == Some(dev.node_name.as_str())
                }
            };
        }
        list.sort_by_key(|a| a.node_id);
        if let Ok(mut g) = shared.devices.lock() {
            *g = list;
        }
        if let Ok(mut s) = shared.default_sink_name.lock() {
            s.clone_from(&self.default_sink);
        }
        if let Ok(mut s) = shared.default_source_name.lock() {
            s.clone_from(&self.default_source);
        }
    }
}

#[allow(clippy::too_many_lines)]
fn run_pw_thread_loop(
    cmd_rx: pw::channel::Receiver<PwControlCmd>,
    params: &Arc<AudioParamBlock>,
    rvc_rt: RvcRtEndpoint,
    graph: &Arc<SharedGraphState>,
    stop_flag: &Arc<AtomicBool>,
    on_hotplug: &HotplugNotifyFn,
) {
    pw::init();

    let Ok(mainloop) = pw::main_loop::MainLoopRc::new(None) else {
        set_err(graph, "Failed creating PipeWire MainLoop");
        return;
    };
    let Ok(context) = pw::context::ContextRc::new(&mainloop, None) else {
        set_err(graph, "Failed creating PipeWire Context");
        return;
    };
    let core = match context.connect_rc(None) {
        Ok(c) => c,
        Err(e) => {
            set_err(
                graph,
                &format!("PipeWire daemon not reachable ({e}); running in offline audio mode."),
            );
            let _attached = cmd_rx.attach(mainloop.loop_(), {
                let ml = mainloop.clone();
                move |cmd| {
                    if matches!(cmd, PwControlCmd::Shutdown) {
                        ml.quit();
                    }
                }
            });
            if !stop_flag.load(Ordering::Acquire) {
                mainloop.run();
            }
            return;
        }
    };

    graph.connected.store(true, Ordering::Release);
    if let Ok(mut e) = graph.last_error.lock() {
        *e = None;
    }

    let Ok(registry) = core.get_registry_rc() else {
        set_err(graph, "Failed binding PipeWire Registry");
        return;
    };

    let tracker = Rc::new(RefCell::new(LocalRegistryTracker {
        nodes: HashMap::new(),
        playback_streams: HashSet::new(),
        loopback_video_nodes: HashSet::new(),
        video_links_out_node: HashMap::new(),
        metadata_proxies: HashMap::new(),
        default_sink: None,
        default_source: None,
    }));

    let reg_weak = registry.downgrade();
    let tracker_global = Rc::clone(&tracker);
    let graph_global = Arc::clone(graph);
    let hotplug_global = Arc::clone(on_hotplug);

    let _reg_listener = registry
        .add_listener_local()
        .global(move |obj| {
            let Some(props) = obj.props else {
                return;
            };
            match obj.type_ {
                ObjectType::Node => {
                    let Some(media_class) = props.get("media.class") else {
                        return;
                    };
                    let node_name = props.get("node.name").unwrap_or("unknown_node").to_owned();
                    if media_class == "Stream/Output/Audio" {
                        if node_name != "lu.speaker_eq.output"
                            && node_name != "lu.virtual_mic.sidetone"
                        {
                            tracker_global.borrow_mut().playback_streams.insert(obj.id);
                        }
                        return;
                    }
                    if media_class == "Video/Source" {
                        let is_loopback = props
                            .get("api.v4l2.cap.driver")
                            .is_some_and(|d| d.contains("loopback"))
                            || props
                                .get("api.v4l2.cap.card")
                                .is_some_and(|c| c.contains("LU Virtual Camera"))
                            || node_name.contains("virtual_video4linux");
                        if is_loopback {
                            let mut tr = tracker_global.borrow_mut();
                            tr.loopback_video_nodes.insert(obj.id);
                            tr.sync_vcam_links(&graph_global);
                        }
                        return;
                    }
                    let kind = match media_class {
                        "Audio/Sink" => AudioDeviceKind::OutputSink,
                        "Audio/Source" | "Audio/Source/Virtual" => AudioDeviceKind::InputSource,
                        _ => return,
                    };
                    let friendly = props
                        .get("node.description")
                        .or_else(|| props.get("node.nick"))
                        .unwrap_or(&node_name)
                        .to_owned();
                    let is_virtual_lu = node_name == LU_VIRTUAL_MIC_NODE_NAME
                        || node_name == LU_SPEAKER_EQ_NODE_NAME;
                    let info = AudioDeviceInfo {
                        node_id: obj.id,
                        node_name,
                        friendly_name: friendly,
                        kind,
                        is_default: false,
                        is_virtual_lu,
                        sample_rate_hz: GRAPH_RATE_HZ,
                        channels: 2,
                    };
                    let mut tr = tracker_global.borrow_mut();
                    tr.nodes.insert(obj.id, info);
                    tr.sync_to_shared(&graph_global);
                }
                ObjectType::Metadata => {
                    if props.get("metadata.name") != Some("default") {
                        return;
                    }
                    let Some(reg) = reg_weak.upgrade() else {
                        return;
                    };
                    let Ok(meta) = reg.bind::<Metadata, _>(obj) else {
                        return;
                    };
                    let meta_rc = Rc::new(meta);
                    let tr_meta = Rc::clone(&tracker_global);
                    let gr_meta = Arc::clone(&graph_global);
                    let hp_meta = Arc::clone(&hotplug_global);
                    let listener = meta_rc
                        .add_listener_local()
                        .property(move |_subject, key, _type, value| {
                            let Some(k) = key else {
                                return 0;
                            };
                            let parsed_name = value.and_then(extract_json_name_field);
                            let mut changed_hw_route = false;
                            {
                                let mut tr = tr_meta.borrow_mut();
                                if k == "default.audio.sink" {
                                    if parsed_name.as_deref() != Some(LU_SPEAKER_EQ_NODE_NAME)
                                        && tr.default_sink != parsed_name
                                    {
                                        tr.default_sink = parsed_name;
                                        changed_hw_route = true;
                                    }
                                    tr.sync_to_shared(&gr_meta);
                                } else if k == "default.audio.source" {
                                    if parsed_name.as_deref() != Some(LU_VIRTUAL_MIC_NODE_NAME)
                                        && tr.default_source != parsed_name
                                    {
                                        tr.default_source = parsed_name;
                                        changed_hw_route = true;
                                    }
                                    tr.sync_to_shared(&gr_meta);
                                }
                            }
                            if changed_hw_route {
                                hp_meta();
                            }
                            0
                        })
                        .register();
                    let mut tr = tracker_global.borrow_mut();
                    tr.metadata_proxies
                        .insert(obj.id, (meta_rc, Box::new(listener)));
                }
                ObjectType::Link => {
                    if let Some(out_id) = props
                        .get("link.output.node")
                        .and_then(|s| s.parse::<u32>().ok())
                    {
                        let mut tr = tracker_global.borrow_mut();
                        tr.video_links_out_node.insert(obj.id, out_id);
                        tr.sync_vcam_links(&graph_global);
                    }
                }
                _ => {}
            }
        })
        .global_remove({
            let tr_rem = Rc::clone(&tracker);
            let gr_rem = Arc::clone(graph);
            move |id| {
                let mut tr = tr_rem.borrow_mut();
                tr.playback_streams.remove(&id);
                let removed_vcam_node = tr.loopback_video_nodes.remove(&id);
                let removed_link = tr.video_links_out_node.remove(&id).is_some();
                if removed_vcam_node || removed_link {
                    tr.sync_vcam_links(&gr_rem);
                }
                let removed_node = tr.nodes.remove(&id).is_some();
                let removed_meta = tr.metadata_proxies.remove(&id).is_some();
                if removed_node || removed_meta {
                    tr.sync_to_shared(&gr_rem);
                }
            }
        })
        .register();

    let speaker_holder: Rc<RefCell<Option<ActiveSpeakerStreams>>> = Rc::new(RefCell::new(None));
    let vmic_node_holder: Rc<RefCell<Option<PersistentVirtualMicNode>>> =
        Rc::new(RefCell::new(None));
    let mic_cap_holder: Rc<RefCell<Option<ActiveMicCaptureStreams>>> = Rc::new(RefCell::new(None));
    let rvc_slot: Arc<Mutex<Option<RvcRtEndpoint>>> = Arc::new(Mutex::new(Some(rvc_rt)));

    let ml_quit = mainloop.clone();
    let core_cmd = core.clone();
    let params_cmd = Arc::clone(params);
    let graph_cmd = Arc::clone(graph);
    let spk_cmd = Rc::clone(&speaker_holder);
    let vmic_cmd = Rc::clone(&vmic_node_holder);
    let cap_cmd = Rc::clone(&mic_cap_holder);
    let rvc_cmd = Arc::clone(&rvc_slot);
    let tr_cmd = Rc::clone(&tracker);

    let _attached = cmd_rx.attach(mainloop.loop_(), move |cmd| match cmd {
        PwControlCmd::Shutdown => {
            *spk_cmd.borrow_mut() = None;
            reclaim_mic_capture(&mut cap_cmd.borrow_mut());
            reclaim_vmic_node(&mut vmic_cmd.borrow_mut());
            let _ = core_cmd.sync(0);
            ml_quit.quit();
        }
        PwControlCmd::SelectHardwareDefaultSink { sink_node_name } => {
            tr_cmd.borrow().set_hardware_default_sink(&sink_node_name);
        }
        PwControlCmd::ReconfigureStreams {
            speaker_eq_enabled,
            target_sink_node,
            virtual_mic_enabled,
            sidetone_enabled,
            target_source_node,
        } => {
            let speaker_needs_rebuild = speaker_eq_enabled != spk_cmd.borrow().is_some();
            if speaker_needs_rebuild {
                *spk_cmd.borrow_mut() = None;
                graph_cmd.speaker_eq_active.store(false, Ordering::Release);
                if speaker_eq_enabled {
                    tr_cmd.borrow().clear_playback_stream_pins();
                    match build_speaker_eq_streams(&core_cmd, &params_cmd, &graph_cmd) {
                        Ok(streams) => {
                            graph_cmd.speaker_eq_active.store(true, Ordering::Release);
                            *spk_cmd.borrow_mut() = Some(streams);
                        }
                        Err(e) => {
                            set_err(&graph_cmd, &format!("Speaker EQ stream error: {e}"));
                        }
                    }
                }
            }

            if !virtual_mic_enabled {
                reclaim_mic_capture(&mut cap_cmd.borrow_mut());
                reclaim_vmic_node(&mut vmic_cmd.borrow_mut());
                graph_cmd
                    .virtual_mic_registered
                    .store(false, Ordering::Release);
                graph_cmd.sidetone_active.store(false, Ordering::Release);
                return;
            }

            if vmic_cmd.borrow().is_none() {
                match build_persistent_vmic_node(&core_cmd) {
                    Ok(node) => {
                        graph_cmd
                            .virtual_mic_registered
                            .store(true, Ordering::Release);
                        *vmic_cmd.borrow_mut() = Some(node);
                    }
                    Err(e) => {
                        set_err(&graph_cmd, &format!("LU Virtual Mic node error: {e}"));
                        return;
                    }
                }
            }

            let desired_sidetone_sink =
                sidetone_enabled.then(|| target_sink_node.clone()).flatten();
            let cap_needs_rebuild = match cap_cmd.borrow().as_ref() {
                None => true,
                Some(cur) => {
                    cur.applied_target_source != target_source_node
                        || cur.applied_sidetone != sidetone_enabled
                        || cur.applied_sidetone_sink != desired_sidetone_sink
                }
            };
            if cap_needs_rebuild {
                reclaim_mic_capture(&mut cap_cmd.borrow_mut());
                graph_cmd.sidetone_active.store(false, Ordering::Release);

                let vmic_tx_slot = vmic_cmd
                    .borrow()
                    .as_ref()
                    .map(|n| Arc::clone(&n.vmic_tx_slot));
                if let Some(tx_slot) = vmic_tx_slot
                    && let Some(vmic_tx) = tx_slot.lock().ok().and_then(|mut g| g.take())
                    && let Some(rvc_ep) = rvc_cmd.lock().ok().and_then(|mut g| g.take())
                {
                    match build_mic_capture_streams(
                        &core_cmd,
                        &params_cmd,
                        &graph_cmd,
                        vmic_tx,
                        Arc::clone(&tx_slot),
                        rvc_ep,
                        Arc::clone(&rvc_cmd),
                        target_source_node.as_deref(),
                        sidetone_enabled,
                        target_sink_node.as_deref(),
                    ) {
                        Ok(cap) => {
                            graph_cmd
                                .sidetone_active
                                .store(sidetone_enabled, Ordering::Release);
                            *cap_cmd.borrow_mut() = Some(cap);
                        }
                        Err((e, ret_tx, ret_ep)) => {
                            if let Ok(mut g) = tx_slot.lock() {
                                *g = Some(ret_tx);
                            }
                            if let Ok(mut g) = rvc_cmd.lock() {
                                *g = Some(ret_ep);
                            }
                            set_err(&graph_cmd, &format!("LU Studio Mic capture error: {e}"));
                        }
                    }
                }
            }
        }
    });

    if !stop_flag.load(Ordering::Acquire) {
        mainloop.run();
    }
    graph.connected.store(false, Ordering::Release);
    graph.speaker_eq_active.store(false, Ordering::Release);
    graph.virtual_mic_registered.store(false, Ordering::Release);
    thread::sleep(Duration::from_millis(5));
}

fn extract_json_name_field(raw_json: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    val.get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

fn set_err(graph: &SharedGraphState, msg: &str) {
    if let Ok(mut g) = graph.last_error.lock() {
        *g = Some(msg.to_owned());
    }
}
