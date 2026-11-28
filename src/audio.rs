// Motor de audio nativo en un hilo dedicado: ecualizador paramétrico de 5 bandas,
// ReplayGain con protección de pico, gapless, crossfade y cambio de dispositivo.
use std::fs;
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use lofty::file::AudioFile;
use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::source::SeekError;
use rodio::{
    ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Sample, SampleRate, Source,
};
use tauri::{AppHandle, Emitter};

use crate::models::{AudioDeviceInfo, AudioSettings, PlaybackRequest, PlayerSnapshot};
use crate::paths::Paths;

const EQ_FREQS: [f64; 5] = [60.0, 230.0, 910.0, 3600.0, 12000.0];
const EQ_Q: [f64; 5] = [0.85, 1.1, 1.1, 1.1, 0.85];
const MAX_EQ_CHANNELS: usize = 8;

/// Estado compartido lock-free para ecualizador y ReplayGain en tiempo real.
pub struct DspShared {
    eq_enabled: AtomicBool,
    eq_gains_cd: [AtomicI32; 5], // centidB (-1200..=1200)
    replay_gain_mode: AtomicI32, // 0 = off, 1 = track, 2 = album
    revision: AtomicU64,
}

impl DspShared {
    pub fn from_settings(settings: &AudioSettings) -> Self {
        let shared = Self {
            eq_enabled: AtomicBool::new(settings.eq_enabled),
            eq_gains_cd: std::array::from_fn(|i| {
                let db = settings.eq_bands.get(i).copied().unwrap_or(0.0);
                AtomicI32::new(encode_cd(db))
            }),
            replay_gain_mode: AtomicI32::new(encode_rg_mode(&settings.replay_gain)),
            revision: AtomicU64::new(1),
        };
        shared
    }

    pub fn update(&self, settings: &AudioSettings) {
        self.eq_enabled
            .store(settings.eq_enabled, Ordering::Relaxed);
        for (i, slot) in self.eq_gains_cd.iter().enumerate() {
            let db = settings.eq_bands.get(i).copied().unwrap_or(0.0);
            slot.store(encode_cd(db), Ordering::Relaxed);
        }
        self.replay_gain_mode
            .store(encode_rg_mode(&settings.replay_gain), Ordering::Relaxed);
        self.revision.fetch_add(1, Ordering::Release);
    }
}

fn encode_cd(db: f32) -> i32 {
    if !db.is_finite() {
        return 0;
    }
    (db.clamp(-12.0, 12.0) * 100.0).round() as i32
}

fn encode_rg_mode(mode: &str) -> i32 {
    match mode.trim().to_ascii_lowercase().as_str() {
        "track" => 1,
        "album" => 2,
        _ => 0,
    }
}

#[derive(Clone, Copy, Default)]
struct BiquadCoeffs {
    active: bool,
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

#[derive(Clone, Copy, Default)]
struct BiquadState {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl BiquadState {
    #[inline]
    fn reset(&mut self) {
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.y1 = 0.0;
        self.y2 = 0.0;
    }

    #[inline]
    fn process(&mut self, c: &BiquadCoeffs, x: f64) -> f64 {
        let y = c.b0 * x + c.b1 * self.x1 + c.b2 * self.x2 - c.a1 * self.y1 - c.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = if y.is_finite() { y } else { 0.0 };
        self.y1
    }
}

fn peaking_biquad(sample_rate: f64, freq: f64, q: f64, gain_db: f64) -> BiquadCoeffs {
    if gain_db.abs() < 0.05 || sample_rate <= 0.0 || freq >= sample_rate * 0.48 {
        return BiquadCoeffs::default();
    }
    let a = 10f64.powf(gain_db / 40.0);
    let w0 = std::f64::consts::TAU * (freq / sample_rate);
    let (sin_w0, cos_w0) = w0.sin_cos();
    let alpha = sin_w0 / (2.0 * q.max(0.1));

    let b0 = 1.0 + alpha * a;
    let b1 = -2.0 * cos_w0;
    let b2 = 1.0 - alpha * a;
    let a0 = 1.0 + alpha / a;
    let a1 = -2.0 * cos_w0;
    let a2 = 1.0 - alpha / a;
    let inv_a0 = 1.0 / a0;

    BiquadCoeffs {
        active: true,
        b0: b0 * inv_a0,
        b1: b1 * inv_a0,
        b2: b2 * inv_a0,
        a1: a1 * inv_a0,
        a2: a2 * inv_a0,
    }
}

#[derive(Clone, Copy)]
struct ReplayGainMeta {
    track_db: Option<f32>,
    track_peak: Option<f32>,
    album_db: Option<f32>,
    album_peak: Option<f32>,
}

impl ReplayGainMeta {
    fn from_request(req: &PlaybackRequest) -> Self {
        Self {
            track_db: req.replay_gain_db,
            track_peak: req.replay_gain_peak,
            album_db: req.replay_gain_album_db,
            album_peak: req.replay_gain_album_peak,
        }
    }

    fn linear_gain(&self, mode: i32) -> f32 {
        let (gain_db, peak) = match mode {
            1 => (
                self.track_db.or(self.album_db),
                self.track_peak.or(self.album_peak),
            ),
            2 => (
                self.album_db.or(self.track_db),
                self.album_peak.or(self.track_peak),
            ),
            _ => return 1.0,
        };
        compute_replay_gain_linear(gain_db, peak)
    }
}

pub fn compute_replay_gain_linear(gain_db: Option<f32>, peak: Option<f32>) -> f32 {
    let Some(db) = gain_db.filter(|v| v.is_finite()) else {
        return 1.0;
    };
    let mut linear = 10f32.powf(db.clamp(-24.0, 18.0) / 20.0);
    if let Some(p) = peak.filter(|p| p.is_finite() && *p > 0.0) {
        if linear * p > 0.99 {
            linear = 0.99 / p;
        }
    }
    linear.clamp(0.1, 2.5)
}

#[inline]
fn soft_limit(sample: f64) -> f32 {
    let x = sample as f32;
    if x.abs() <= 0.96 {
        x
    } else if x > 0.0 {
        0.96 + 0.039 * ((x - 0.96) * 10.0).tanh()
    } else {
        -0.96 + 0.039 * ((x + 0.96) * 10.0).tanh()
    }
}

struct TrackTelemetry {
    started: AtomicBool,
    frames_played: AtomicU64,
    sample_rate: u32,
}

impl TrackTelemetry {
    fn new(sample_rate: u32) -> Self {
        Self {
            started: AtomicBool::new(false),
            frames_played: AtomicU64::new(0),
            sample_rate: sample_rate.max(1),
        }
    }

    fn elapsed_secs(&self) -> f64 {
        self.frames_played.load(Ordering::Relaxed) as f64 / f64::from(self.sample_rate)
    }
}

/// Fuente DSP que aplica ReplayGain + ecualizador paramétrico de 5 bandas y expone
/// telemetría exacta de fotogramas reproducidos para gapless y crossfade sin deriva.
struct DspSource<S> {
    inner: S,
    dsp: Arc<DspShared>,
    rg: ReplayGainMeta,
    telemetry: Arc<TrackTelemetry>,
    cached_revision: u64,
    cached_sample_rate: u32,
    cached_channels: usize,
    rg_gain: f32,
    eq_active: bool,
    filters: [BiquadCoeffs; 5],
    states: [[BiquadState; MAX_EQ_CHANNELS]; 5],
    channel_idx: usize,
    local_frames: u64,
    samples_until_sync: usize,
}

impl<S: Source> DspSource<S> {
    fn new(
        inner: S,
        dsp: Arc<DspShared>,
        rg: ReplayGainMeta,
        telemetry: Arc<TrackTelemetry>,
    ) -> Self {
        let sr = inner.sample_rate().get();
        let ch = (inner.channels().get() as usize).clamp(1, MAX_EQ_CHANNELS);
        let mut src = Self {
            inner,
            dsp,
            rg,
            telemetry,
            cached_revision: 0,
            cached_sample_rate: sr,
            cached_channels: ch,
            rg_gain: 1.0,
            eq_active: false,
            filters: [BiquadCoeffs::default(); 5],
            states: [[BiquadState::default(); MAX_EQ_CHANNELS]; 5],
            channel_idx: 0,
            local_frames: 0,
            samples_until_sync: 0,
        };
        src.sync_params();
        src
    }

    fn sync_params(&mut self) {
        let rev = self.dsp.revision.load(Ordering::Acquire);
        let sr = self.inner.sample_rate().get();
        let ch = (self.inner.channels().get() as usize).clamp(1, MAX_EQ_CHANNELS);
        if rev == self.cached_revision
            && sr == self.cached_sample_rate
            && ch == self.cached_channels
        {
            return;
        }
        self.cached_revision = rev;
        self.cached_sample_rate = sr;
        self.cached_channels = ch;
        self.rg_gain = self
            .rg
            .linear_gain(self.dsp.replay_gain_mode.load(Ordering::Relaxed));

        let enabled = self.dsp.eq_enabled.load(Ordering::Relaxed);
        if !enabled {
            self.eq_active = false;
            return;
        }
        let mut any = false;
        for (i, coeff) in self.filters.iter_mut().enumerate() {
            let db = f64::from(self.dsp.eq_gains_cd[i].load(Ordering::Relaxed)) / 100.0;
            *coeff = peaking_biquad(f64::from(sr), EQ_FREQS[i], EQ_Q[i], db);
            if coeff.active {
                any = true;
            }
        }
        self.eq_active = any;
    }

    fn reset_filter_states(&mut self) {
        for band in &mut self.states {
            for ch in band {
                ch.reset();
            }
        }
    }
}

impl<S: Source> Iterator for DspSource<S> {
    type Item = Sample;

    #[inline]
    fn next(&mut self) -> Option<Sample> {
        let raw = self.inner.next()?;
        if !self.telemetry.started.load(Ordering::Relaxed) {
            self.telemetry.started.store(true, Ordering::Release);
        }
        if self.samples_until_sync == 0 {
            self.sync_params();
            self.telemetry
                .frames_played
                .store(self.local_frames, Ordering::Relaxed);
            self.samples_until_sync = 256 * self.cached_channels;
        } else {
            self.samples_until_sync -= 1;
        }

        let ch = self.channel_idx.min(MAX_EQ_CHANNELS - 1);
        self.channel_idx += 1;
        if self.channel_idx >= self.cached_channels {
            self.channel_idx = 0;
            self.local_frames += 1;
        }

        let scaled = raw * self.rg_gain;
        if !self.eq_active {
            return Some(if (self.rg_gain - 1.0).abs() > 0.01 {
                soft_limit(f64::from(scaled))
            } else {
                scaled
            });
        }

        let mut x = f64::from(scaled);
        for (band_idx, coeff) in self.filters.iter().enumerate() {
            if coeff.active {
                x = self.states[band_idx][ch].process(coeff, x);
            }
        }
        Some(soft_limit(x))
    }
}

impl<S: Source> Source for DspSource<S> {
    #[inline]
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    #[inline]
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }

    #[inline]
    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(pos)?;
        self.reset_filter_states();
        self.channel_idx = 0;
        let frames = (pos.as_secs_f64() * f64::from(self.telemetry.sample_rate)).round() as u64;
        self.local_frames = frames;
        self.telemetry
            .frames_played
            .store(frames, Ordering::Release);
        Ok(())
    }
}

// ---------- control y bucle de audio ----------

#[derive(Clone)]
pub struct AudioHandle {
    tx: Sender<AudioCmd>,
    dsp: Arc<DspShared>,
}

enum AudioCmd {
    Play {
        request: Box<PlaybackRequest>,
        reply: Sender<Result<f64, String>>,
    },
    QueueNext {
        request: Box<PlaybackRequest>,
        reply: Sender<Result<(), String>>,
    },
    ClearQueued,
    Pause(Sender<Result<(), String>>),
    Resume(Sender<Result<(), String>>),
    Stop(Sender<Result<(), String>>),
    Seek {
        position: f64,
        reply: Sender<Result<(), String>>,
    },
    Volume {
        value: f32,
        reply: Sender<Result<(), String>>,
    },
    ApplySettings {
        settings: AudioSettings,
        reply: Sender<Result<Option<String>, String>>,
    },
    Query(Sender<PlayerSnapshot>),
}

impl AudioHandle {
    pub fn spawn(app: AppHandle, paths: Paths, initial: AudioSettings) -> Self {
        let dsp = Arc::new(DspShared::from_settings(&initial));
        let (tx, rx) = mpsc::channel();
        let thread_dsp = dsp.clone();
        std::thread::Builder::new()
            .name("davusic-audio".into())
            .spawn(move || audio_loop(app, paths, rx, thread_dsp, initial))
            .ok();
        Self { tx, dsp }
    }

    pub fn play(&self, request: PlaybackRequest) -> Result<f64, String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(AudioCmd::Play {
                request: Box::new(request),
                reply: tx,
            })
            .map_err(|_| "El motor de audio no está disponible.".to_string())?;
        rx.recv_timeout(Duration::from_secs(25))
            .map_err(|_| "El motor de audio tardó demasiado en responder.".to_string())?
    }

    pub fn queue_next(&self, request: PlaybackRequest) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(AudioCmd::QueueNext {
                request: Box::new(request),
                reply: tx,
            })
            .map_err(|_| "El motor de audio no está disponible.".to_string())?;
        rx.recv_timeout(Duration::from_secs(8))
            .map_err(|_| "El motor de audio tardó demasiado en encolar.".to_string())?
    }

    pub fn clear_queued(&self) {
        let _ = self.tx.send(AudioCmd::ClearQueued);
    }

    pub fn pause(&self) -> Result<(), String> {
        self.simple(AudioCmd::Pause)
    }

    pub fn resume(&self) -> Result<(), String> {
        self.simple(AudioCmd::Resume)
    }

    pub fn stop(&self) -> Result<(), String> {
        self.simple(AudioCmd::Stop)
    }

    fn simple(
        &self,
        make: impl FnOnce(Sender<Result<(), String>>) -> AudioCmd,
    ) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(make(tx))
            .map_err(|_| "El motor de audio no está disponible.".to_string())?;
        rx.recv_timeout(Duration::from_secs(6))
            .map_err(|_| "El motor de audio no respondió.".to_string())?
    }

    pub fn seek(&self, position: f64) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(AudioCmd::Seek {
                position,
                reply: tx,
            })
            .map_err(|_| "El motor de audio no está disponible.".to_string())?;
        rx.recv_timeout(Duration::from_secs(6))
            .map_err(|_| "El motor de audio no respondió.".to_string())?
    }

    pub fn volume(&self, value: f32) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(AudioCmd::Volume { value, reply: tx })
            .map_err(|_| "El motor de audio no está disponible.".to_string())?;
        rx.recv_timeout(Duration::from_secs(6))
            .map_err(|_| "El motor de audio no respondió.".to_string())?
    }

    pub fn apply_settings(&self, settings: AudioSettings) -> Result<Option<String>, String> {
        self.dsp.update(&settings);
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(AudioCmd::ApplySettings {
                settings,
                reply: tx,
            })
            .map_err(|_| "El motor de audio no está disponible.".to_string())?;
        rx.recv_timeout(Duration::from_secs(8))
            .map_err(|_| "El motor de audio no respondió.".to_string())?
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(AudioCmd::Query(tx)).is_err() {
            return PlayerSnapshot::default();
        }
        rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default()
    }
}

pub fn list_output_devices() -> Vec<AudioDeviceInfo> {
    let host = rodio::cpal::default_host();
    let default_id = host.default_output_device().map(|d| d.id());
    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dev in devices {
        let Ok(desc) = dev.description() else {
            continue;
        };
        if desc.driver().is_some_and(|driver| driver == "null") {
            continue;
        }
        let name = desc.name().trim().to_string();
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        out.push(AudioDeviceInfo {
            is_default: Some(dev.id()) == default_id,
            name,
        });
    }
    out.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn open_sink(requested: Option<&str>) -> Result<(MixerDeviceSink, Option<String>), String> {
    if let Some(target) = requested.map(str::trim).filter(|name| !name.is_empty()) {
        let host = rodio::cpal::default_host();
        if let Ok(devices) = host.output_devices() {
            for dev in devices {
                if let Ok(desc) = dev.description() {
                    if desc.name() == target {
                        let sink = DeviceSinkBuilder::from_device(dev)
                            .and_then(|b| b.open_sink_or_fallback())
                            .map_err(|e| format!("No se pudo abrir «{target}»: {e}"))?;
                        return Ok((sink, Some(target.to_string())));
                    }
                }
            }
        }
        return Err(format!("No se encontró el dispositivo «{target}»."));
    }
    let sink = DeviceSinkBuilder::open_default_sink()
        .map_err(|error| format!("No se pudo abrir la salida de audio: {error}"))?;
    let active_name = rodio::cpal::default_host()
        .default_output_device()
        .and_then(|d| d.description().ok().map(|desc| desc.name().to_string()));
    Ok((sink, active_name))
}

#[derive(Clone)]
struct TrackSlot {
    request: PlaybackRequest,
    id: String,
    duration: f64,
    telemetry: Arc<TrackTelemetry>,
}

struct QueuedSlot {
    slot: TrackSlot,
    appended_gapless: bool,
}

struct CrossfadeState {
    outgoing_idx: usize,
    incoming: TrackSlot,
    started_at_remaining: f64,
}

struct EngineRig {
    _sink: MixerDeviceSink,
    active_device: Option<String>,
    players: [Player; 2],
    active_idx: usize,
}

impl EngineRig {
    fn build(requested_device: Option<&str>) -> Result<Self, String> {
        let (sink, active_device) = open_sink(requested_device)?;
        let p0 = Player::connect_new(sink.mixer());
        let p1 = Player::connect_new(sink.mixer());
        Ok(Self {
            _sink: sink,
            active_device,
            players: [p0, p1],
            active_idx: 0,
        })
    }

    fn active(&self) -> &Player {
        &self.players[self.active_idx]
    }

    fn inactive(&self) -> &Player {
        &self.players[1 - self.active_idx]
    }

    fn clear_all(&self) {
        self.players[0].clear();
        self.players[1].clear();
    }
}

/// En iOS la sesión por defecto («solo ambient») enmudece con el interruptor de
/// silencio y se detiene al bloquear la pantalla. Un reproductor de música necesita
/// la categoría «playback» (junto con `UIBackgroundModes: audio` en Info.ios.plist).
#[cfg(target_os = "ios")]
fn configure_ios_audio_session() {
    use objc2_avf_audio::{AVAudioSession, AVAudioSessionCategoryPlayback};
    // SAFETY: API documentada de AVFoundation; la sesión es un singleton del sistema
    // y se configura una sola vez antes de abrir la salida de audio.
    unsafe {
        let session = AVAudioSession::sharedInstance();
        if let Some(category) = AVAudioSessionCategoryPlayback {
            let _ = session.setCategory_error(category);
        }
        let _ = session.setActive_error(true);
    }
}

fn audio_loop(
    app: AppHandle,
    paths: Paths,
    rx: Receiver<AudioCmd>,
    dsp: Arc<DspShared>,
    initial: AudioSettings,
) {
    #[cfg(target_os = "ios")]
    configure_ios_audio_session();
    let mut requested_device = initial.audio_device.clone();
    let mut rig =
        match EngineRig::build(requested_device.as_deref()).or_else(|_| EngineRig::build(None)) {
            Ok(rig) => rig,
            Err(message) => {
                let _ = app.emit("playback-error", serde_json::json!({ "message": message }));
                drain_no_device(rx);
                return;
            }
        };

    let mut volume: f32 = 1.0;
    let mut crossfade_secs: f32 = initial.crossfade_secs.clamp(0.0, 8.0);
    let mut current: Option<TrackSlot> = None;
    let mut queued: Option<QueuedSlot> = None;
    let mut crossfade: Option<CrossfadeState> = None;
    let mut ended_pending = false;
    let mut last_playing = false;

    loop {
        // Pista terminada y sin nada encolado: no hay transiciones que vigilar.
        let finished = current.is_some()
            && !last_playing
            && queued.is_none()
            && crossfade.is_none()
            && rig.active().empty();
        let idle_or_paused = current.is_none()
            || finished
            || (rig.active().is_paused() && !rig.active().empty() && crossfade.is_none());
        let timeout_ms = if crossfade.is_some() {
            35
        } else if let Some(slot) = current.as_ref() {
            let rem = (slot.duration - slot.telemetry.elapsed_secs()).max(0.0);
            if queued.is_some() && rem < f64::from(crossfade_secs) + 1.5 {
                45
            } else {
                140
            }
        } else {
            160
        };

        let event = if idle_or_paused {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(Duration::from_millis(timeout_ms))
        };

        match event {
            Ok(AudioCmd::Play { request, reply }) => {
                rig.clear_all();
                queued = None;
                crossfade = None;
                ended_pending = false;
                match decode_and_wrap(&paths, &request, &dsp) {
                    Ok((source, mut duration, telemetry)) => {
                        if duration <= 0.0 {
                            duration = request.duration;
                        }
                        let active = rig.active();
                        active.set_volume(volume);
                        active.append(source);
                        active.play();
                        last_playing = true;
                        current = Some(TrackSlot {
                            id: request.id.clone(),
                            request: (*request).clone(),
                            duration,
                            telemetry,
                        });
                        let _ = reply.send(Ok(duration));
                    }
                    Err(error) => {
                        current = None;
                        last_playing = false;
                        let _ = app.emit("playback-error", serde_json::json!({ "message": error }));
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Ok(AudioCmd::QueueNext { request, reply }) => {
                if current.is_none() {
                    let _ = reply.send(Ok(()));
                    continue;
                }
                if let Some(q) = queued.as_ref() {
                    if q.slot.id == request.id {
                        let _ = reply.send(Ok(()));
                        continue;
                    }
                    // Si ya habíamos encadenado otra pista distinta al Player, no se puede sacar sin limpiar;
                    // reemplazamos sólo si aún no se había anexado físicamente.
                    if q.appended_gapless {
                        let _ = reply.send(Ok(()));
                        continue;
                    }
                }
                match decode_and_wrap(&paths, &request, &dsp) {
                    Ok((source, mut duration, telemetry)) => {
                        if duration <= 0.0 {
                            duration = request.duration;
                        }
                        let slot = TrackSlot {
                            id: request.id.clone(),
                            request: (*request).clone(),
                            duration,
                            telemetry,
                        };
                        let use_crossfade = crossfade_secs >= 0.25
                            && current
                                .as_ref()
                                .is_some_and(|c| c.duration > f64::from(crossfade_secs) + 1.5);
                        if use_crossfade {
                            rig.inactive().clear();
                            rig.inactive().set_volume(0.0);
                            rig.inactive().append(source);
                            rig.inactive().pause();
                            queued = Some(QueuedSlot {
                                slot,
                                appended_gapless: false,
                            });
                        } else {
                            rig.active().append(source);
                            queued = Some(QueuedSlot {
                                slot,
                                appended_gapless: true,
                            });
                        }
                        let _ = reply.send(Ok(()));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Ok(AudioCmd::ClearQueued) => {
                if let Some(q) = queued.take() {
                    if !q.appended_gapless {
                        rig.inactive().clear();
                    }
                    // Si ya iba gapless dentro del active player y el usuario reordenó la cola,
                    // se deja terminar la pista actual sin interrupción brusca; no se pudo sacar de sources queue,
                    // así que el cambio se aplica cuando Play o Skip ocurra.
                }
                crossfade = None;
            }
            Ok(AudioCmd::Pause(reply)) => {
                if rig.active().empty() && crossfade.is_none() {
                    let _ = reply.send(Err("No hay una pista sonando.".into()));
                } else {
                    rig.players[0].pause();
                    rig.players[1].pause();
                    let _ = reply.send(Ok(()));
                }
            }
            Ok(AudioCmd::Resume(reply)) => {
                if rig.active().empty() && crossfade.is_none() {
                    let _ = reply.send(Err("La pista ha terminado.".into()));
                } else {
                    rig.active().play();
                    if crossfade.is_some() {
                        rig.inactive().play();
                    }
                    let _ = reply.send(Ok(()));
                }
            }
            Ok(AudioCmd::Stop(reply)) => {
                rig.clear_all();
                current = None;
                queued = None;
                crossfade = None;
                ended_pending = false;
                last_playing = false;
                let _ = reply.send(Ok(()));
            }
            Ok(AudioCmd::Seek { position, reply }) => {
                let target = Duration::from_secs_f64(position.max(0.0));
                if let Some(cf) = crossfade.take() {
                    rig.players[1 - cf.outgoing_idx].clear();
                    rig.active_idx = cf.outgoing_idx;
                    rig.active().set_volume(volume);
                }
                match rig.active().try_seek(target) {
                    Ok(()) => {
                        ended_pending = false;
                        last_playing = !rig.active().empty();
                        let _ = reply.send(Ok(()));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(format!("No se pudo avanzar: {error}")));
                    }
                }
            }
            Ok(AudioCmd::Volume { value, reply }) => {
                volume = value.clamp(0.0, 2.0);
                if crossfade.is_none() {
                    rig.active().set_volume(volume);
                }
                let _ = reply.send(Ok(()));
            }
            Ok(AudioCmd::ApplySettings { settings, reply }) => {
                crossfade_secs = settings.crossfade_secs.clamp(0.0, 8.0);
                let next_dev = settings
                    .audio_device
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if next_dev != requested_device {
                    let prev_slot = current.clone();
                    let prev_pos = prev_slot
                        .as_ref()
                        .map(|s| s.telemetry.elapsed_secs())
                        .unwrap_or(0.0);
                    let was_paused = rig.active().is_paused();
                    match EngineRig::build(next_dev.as_deref()) {
                        Ok(new_rig) => {
                            requested_device = next_dev;
                            rig.clear_all();
                            rig = new_rig;
                            queued = None;
                            crossfade = None;
                            if let Some(slot) = prev_slot {
                                if let Ok((source, dur, telemetry)) =
                                    decode_and_wrap(&paths, &slot.request, &dsp)
                                {
                                    let active = rig.active();
                                    active.set_volume(volume);
                                    active.append(source);
                                    if prev_pos > 0.2 {
                                        let _ = active.try_seek(Duration::from_secs_f64(prev_pos));
                                    }
                                    if was_paused {
                                        active.pause();
                                    } else {
                                        active.play();
                                    }
                                    current = Some(TrackSlot {
                                        id: slot.id,
                                        request: slot.request,
                                        duration: if dur > 0.0 { dur } else { slot.duration },
                                        telemetry,
                                    });
                                } else {
                                    current = None;
                                }
                            }
                            let _ = reply.send(Ok(rig.active_device.clone()));
                        }
                        Err(error) => {
                            let _ = reply.send(Err(error));
                        }
                    }
                } else {
                    let _ = reply.send(Ok(rig.active_device.clone()));
                }
            }
            Ok(AudioCmd::Query(reply)) => {
                // Revisa transiciones antes de construir snapshot para reportar el estado fresco.
                advance_transitions(
                    &app,
                    &mut rig,
                    &mut current,
                    &mut queued,
                    &mut crossfade,
                    &mut ended_pending,
                    &mut last_playing,
                    volume,
                    crossfade_secs,
                );
                let mut snapshot = snapshot_of(&rig, current.as_ref(), queued.as_ref(), volume);
                if ended_pending {
                    snapshot.ended = true;
                    ended_pending = false;
                }
                let _ = reply.send(snapshot);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                advance_transitions(
                    &app,
                    &mut rig,
                    &mut current,
                    &mut queued,
                    &mut crossfade,
                    &mut ended_pending,
                    &mut last_playing,
                    volume,
                    crossfade_secs,
                );
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn advance_transitions(
    app: &AppHandle,
    rig: &mut EngineRig,
    current: &mut Option<TrackSlot>,
    queued: &mut Option<QueuedSlot>,
    crossfade: &mut Option<CrossfadeState>,
    ended_pending: &mut bool,
    last_playing: &mut bool,
    volume: f32,
    crossfade_secs: f32,
) {
    // 1. Transición por crossfade activo entre outgoing e incoming
    if let Some(cf) = crossfade.as_mut() {
        let out_player = &rig.players[cf.outgoing_idx];
        let in_player = &rig.players[1 - cf.outgoing_idx];
        let in_elapsed = cf.incoming.telemetry.elapsed_secs();
        let total_fade = cf.started_at_remaining.max(0.25);
        let progress = (in_elapsed / total_fade).clamp(0.0, 1.0) as f32;
        let angle = progress * std::f32::consts::FRAC_PI_2;
        out_player.set_volume(angle.cos() * volume);
        in_player.set_volume(angle.sin() * volume);

        if progress >= 1.0 || out_player.empty() {
            out_player.clear();
            in_player.set_volume(volume);
            rig.active_idx = 1 - cf.outgoing_idx;
            let new_slot = cf.incoming.clone();
            let new_id = new_slot.id.clone();
            let new_dur = new_slot.duration;
            *current = Some(new_slot);
            *crossfade = None;
            *last_playing = !in_player.empty();
            let _ = app.emit(
                "playback-advanced",
                serde_json::json!({ "track_id": new_id, "duration": new_dur, "mode": "crossfade" }),
            );
        }
        return;
    }

    // 2. Comprobar si arrancó el gapless anexado o si hay que iniciar el crossfade
    if let Some(cur) = current.as_ref() {
        if let Some(q) = queued.as_ref() {
            if q.appended_gapless {
                if q.slot.telemetry.started.load(Ordering::Acquire) {
                    let promoted = queued.take().unwrap().slot;
                    let new_id = promoted.id.clone();
                    let new_dur = promoted.duration;
                    *current = Some(promoted);
                    *last_playing = true;
                    let _ = app.emit(
                        "playback-advanced",
                        serde_json::json!({ "track_id": new_id, "duration": new_dur, "mode": "gapless" }),
                    );
                    return;
                }
            } else if crossfade_secs >= 0.25 && !rig.active().is_paused() {
                let elapsed = cur.telemetry.elapsed_secs();
                let remaining = cur.duration - elapsed;
                if cur.duration > 0.0 && remaining > 0.12 && remaining <= f64::from(crossfade_secs)
                {
                    let incoming = queued.take().unwrap().slot;
                    let out_idx = rig.active_idx;
                    let in_player = &rig.players[1 - out_idx];
                    in_player.set_volume(0.0);
                    in_player.play();
                    *crossfade = Some(CrossfadeState {
                        outgoing_idx: out_idx,
                        incoming,
                        started_at_remaining: remaining.max(0.25),
                    });
                    return;
                }
            }
        }
    }

    // 3. Fin natural sin siguiente pista (o con crossfade desactivado tras último track)
    if let Some(cur) = current.as_ref() {
        let empty = rig.active().empty();
        let playing = !empty && !rig.active().is_paused();
        if empty && *last_playing {
            *ended_pending = true;
            *last_playing = false;
            let _ = app.emit(
                "playback-ended",
                serde_json::json!({ "track_id": cur.id, "duration": cur.duration }),
            );
        } else if playing {
            *last_playing = true;
        }
    }
}

fn snapshot_of(
    rig: &EngineRig,
    current: Option<&TrackSlot>,
    queued: Option<&QueuedSlot>,
    volume: f32,
) -> PlayerSnapshot {
    let active = rig.active();
    let empty = active.empty();
    let position = current
        .map(|s| s.telemetry.elapsed_secs())
        .unwrap_or_else(|| active.get_pos().as_secs_f64());
    let duration = current.map(|c| c.duration).unwrap_or(0.0);
    PlayerSnapshot {
        playing: !empty && !active.is_paused(),
        position: if empty && duration > 0.0 {
            duration
        } else if duration > 0.0 {
            position.min(duration)
        } else {
            position
        },
        duration,
        ended: false,
        track_id: current.map(|c| c.id.clone()).unwrap_or_default(),
        volume: f64::from(volume),
        error: None,
        next_queued: queued.map(|q| q.slot.id.clone()),
        active_device: rig.active_device.clone(),
    }
}

fn drain_no_device(rx: Receiver<AudioCmd>) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            AudioCmd::Play { reply, .. } => {
                let _ = reply.send(Err("No hay salida de audio disponible.".into()));
            }
            AudioCmd::QueueNext { reply, .. }
            | AudioCmd::Pause(reply)
            | AudioCmd::Resume(reply)
            | AudioCmd::Stop(reply)
            | AudioCmd::Seek { reply, .. }
            | AudioCmd::Volume { reply, .. } => {
                let _ = reply.send(Err("No hay salida de audio disponible.".into()));
            }
            AudioCmd::ApplySettings { reply, .. } => {
                let _ = reply.send(Err("No hay salida de audio disponible.".into()));
            }
            AudioCmd::Query(reply) => {
                let _ = reply.send(PlayerSnapshot {
                    error: Some("No hay salida de audio disponible.".into()),
                    ..Default::default()
                });
            }
            AudioCmd::ClearQueued => {}
        }
    }
}

type DecodedTrack = (
    DspSource<Decoder<BufReader<fs::File>>>,
    f64,
    Arc<TrackTelemetry>,
);

fn decode_and_wrap(
    paths: &Paths,
    request: &PlaybackRequest,
    dsp: &Arc<DspShared>,
) -> Result<DecodedTrack, String> {
    if request.path.trim().is_empty() {
        return Err("La pista no tiene una ruta de audio.".into());
    }
    let file_path = if request.source == "demo" {
        materialize_demo(paths, &request.path)?
    } else {
        let path = PathBuf::from(&request.path);
        if !path.is_file() {
            return Err(format!("No se encuentra el archivo: {}", request.path));
        }
        path
    };

    let file = fs::File::open(&file_path)
        .map_err(|error| format!("No se pudo abrir el archivo: {error}"))?;
    let decoder = Decoder::try_from(BufReader::with_capacity(128 * 1024, file))
        .map_err(|error| format!("Formato de audio no reconocido: {error}"))?;
    let mut duration = decoder
        .total_duration()
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let is_mp4 = file_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"));
    if is_mp4
        && request.duration > 0.0
        && (duration <= 0.0 || (request.duration - duration).abs() > 3.0)
    {
        duration = request.duration;
    }
    if duration <= 0.0 && request.duration <= 0.0 {
        if let Ok(tagged) = lofty::read_from_path(&file_path) {
            duration = tagged.properties().duration().as_secs_f64();
        }
    }

    let telemetry = Arc::new(TrackTelemetry::new(decoder.sample_rate().get()));
    let rg = ReplayGainMeta::from_request(request);
    let source = DspSource::new(decoder, dsp.clone(), rg, telemetry.clone());
    Ok((source, duration, telemetry))
}

fn materialize_demo(paths: &Paths, raw: &str) -> Result<PathBuf, String> {
    let name = PathBuf::from(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    let bytes = demo_audio_bytes(&name)
        .ok_or_else(|| format!("La pista de demostración «{name}» no está incluida."))?;
    let target = paths.demo_audio.join(&name);
    if !target.is_file() || fs::metadata(&target).map(|m| m.len()).unwrap_or(0) == 0 {
        fs::write(&target, bytes)
            .map_err(|error| format!("No se pudo preparar la demo: {error}"))?;
    }
    Ok(target)
}

fn demo_audio_bytes(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "bajamar.ogg" => include_bytes!("../frontend/assets/audio/bajamar.ogg").as_slice(),
        "sal-y-miel.ogg" => include_bytes!("../frontend/assets/audio/sal-y-miel.ogg").as_slice(),
        "kilometro-cero.ogg" => {
            include_bytes!("../frontend/assets/audio/kilometro-cero.ogg").as_slice()
        }
        "viento-sur.ogg" => include_bytes!("../frontend/assets/audio/viento-sur.ogg").as_slice(),
        "medianoche.ogg" => include_bytes!("../frontend/assets/audio/medianoche.ogg").as_slice(),
        "cromo.ogg" => include_bytes!("../frontend/assets/audio/cromo.ogg").as_slice(),
        "aguas-lentas.ogg" => {
            include_bytes!("../frontend/assets/audio/aguas-lentas.ogg").as_slice()
        }
        "polen.ogg" => include_bytes!("../frontend/assets/audio/polen.ogg").as_slice(),
        "via-88.ogg" => include_bytes!("../frontend/assets/audio/via-88.ogg").as_slice(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_gain_respects_peak_ceiling() {
        // Con +6 dB (linear ~2.0) pero pico 0.85, limita a 0.99 / 0.85 para no recortar.
        let linear = compute_replay_gain_linear(Some(6.0), Some(0.85));
        assert!((linear - (0.99 / 0.85)).abs() < 0.001);
        assert!((compute_replay_gain_linear(None, Some(0.5)) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn flat_peaking_biquad_is_inactive() {
        let c = peaking_biquad(48000.0, 910.0, 1.1, 0.0);
        assert!(!c.active);
        let active = peaking_biquad(48000.0, 910.0, 1.1, 6.0);
        assert!(active.active);
        assert!(active.b0 > 1.0);
    }
}
