// Motor de audio nativo en un hilo dedicado: ecualizador paramétrico de 5 bandas,
// ReplayGain con protección de pico, gapless, crossfade y cambio de dispositivo.
use std::fs;
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lofty::file::AudioFile;
use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::source::SeekError;
use rodio::{
    ChannelCount, CpalError, CpalErrorKind, Decoder, DeviceSinkBuilder, MixerDeviceSink, Player,
    Sample, SampleRate, Source,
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
        Self {
            eq_enabled: AtomicBool::new(settings.eq_enabled),
            eq_gains_cd: std::array::from_fn(|i| {
                let db = settings.eq_bands.get(i).copied().unwrap_or(0.0);
                AtomicI32::new(encode_cd(db))
            }),
            replay_gain_mode: AtomicI32::new(encode_rg_mode(&settings.replay_gain)),
            revision: AtomicU64::new(1),
        }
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

// ---------- cancelación de pistas encoladas ----------

/// Envoltorio que permite retirar una pista ya anexada a la cola de un `Player`.
///
/// rodio no deja quitar fuentes de en medio de su cola: para el gapless la
/// siguiente canción se encadena detrás de la actual y, si el usuario cambia la
/// cola, esa canción sonaría igualmente («pista fantasma»). Al cancelarla deja de
/// producir muestras y el reproductor salta a lo siguiente sin cortar la actual.
struct Cancellable<S> {
    inner: S,
    cancelled: Arc<AtomicBool>,
}

impl<S> Cancellable<S> {
    fn new(inner: S, cancelled: Arc<AtomicBool>) -> Self {
        Self { inner, cancelled }
    }

    #[inline]
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

impl<S: Source> Iterator for Cancellable<S> {
    type Item = Sample;

    #[inline]
    fn next(&mut self) -> Option<Sample> {
        if self.is_cancelled() {
            None
        } else {
            self.inner.next()
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        if self.is_cancelled() {
            (0, Some(0))
        } else {
            self.inner.size_hint()
        }
    }
}

impl<S: Source> Source for Cancellable<S> {
    #[inline]
    fn current_span_len(&self) -> Option<usize> {
        if self.is_cancelled() {
            Some(0)
        } else {
            self.inner.current_span_len()
        }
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
        self.inner.try_seek(pos)
    }
}

// ---------- control y bucle de audio ----------

/// Se llama cuando el motor pasa solo a la siguiente pista (gapless o crossfade)
/// para que MPRIS y otros observadores muestren la canción que suena de verdad.
pub type AdvanceHook = Arc<dyn Fn(&PlaybackRequest, f64) + Send + Sync>;

/// Se llama cuando la reproducción se detiene sola con la posición en la que quedó
/// y, si fue el final natural de una pista, su ID (`None`: se perdió la salida de
/// audio). Corre en el hilo de audio: no debe esperar al motor.
pub type StopHook = Arc<dyn Fn(f64, Option<&str>) + Send + Sync>;

/// Avisos del motor a quien lo observa (MPRIS).
#[derive(Clone, Default)]
struct EngineHooks {
    advanced: Option<AdvanceHook>,
    stopped: Option<StopHook>,
}

#[derive(Clone)]
pub struct AudioHandle {
    tx: Sender<AudioCmd>,
    dsp: Arc<DspShared>,
    hooks: Arc<parking_lot::Mutex<EngineHooks>>,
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
        let hooks = Arc::new(parking_lot::Mutex::new(EngineHooks::default()));
        let (tx, rx) = mpsc::channel();
        let thread_dsp = dsp.clone();
        let thread_hooks = hooks.clone();
        std::thread::Builder::new()
            .name("davusic-audio".into())
            .spawn(move || audio_loop(app, paths, rx, thread_dsp, initial, thread_hooks))
            .ok();
        Self { tx, dsp, hooks }
    }

    /// Registra el aviso de cambio automático de pista (gapless o crossfade).
    pub fn set_advance_hook(&self, hook: AdvanceHook) {
        self.hooks.lock().advanced = Some(hook);
    }

    /// Registra el aviso de parada automática (fin de la cola, salida perdida).
    pub fn set_stop_hook(&self, hook: StopHook) {
        self.hooks.lock().stopped = Some(hook);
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

fn device_name(device: &rodio::Device) -> Option<String> {
    device
        .description()
        .ok()
        .map(|desc| desc.name().trim().to_string())
        .filter(|name| !name.is_empty())
}

/// El controlador «null» de ALSA acepta audio y lo descarta: abrirlo como
/// respaldo dejaría la app «sonando» en silencio.
fn is_null_device(device: &rodio::Device) -> bool {
    device
        .description()
        .ok()
        .is_some_and(|desc| desc.driver().is_some_and(|driver| driver == "null"))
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
        if is_null_device(&dev) {
            continue;
        }
        let Some(name) = device_name(&dev) else {
            continue;
        };
        if !seen.insert(name.clone()) {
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

/// Errores de cpal que significan que la salida ya no existe y hay que abrir otra.
fn is_fatal_stream_error(kind: CpalErrorKind) -> bool {
    matches!(
        kind,
        CpalErrorKind::DeviceNotAvailable
            | CpalErrorKind::HostUnavailable
            | CpalErrorKind::StreamInvalidated
    )
}

/// Abre una salida y vigila sus errores: si el dispositivo desaparece (auriculares
/// Bluetooth, DAC USB…) se marca `lost` para que el motor abra otra salida.
fn watched_sink(device: rodio::Device, lost: &Arc<AtomicBool>) -> Result<MixerDeviceSink, String> {
    let flag = lost.clone();
    let mut sink = DeviceSinkBuilder::from_device(device)
        .map_err(|error| error.to_string())?
        .with_error_callback(move |error: CpalError| {
            if is_fatal_stream_error(error.kind()) {
                flag.store(true, Ordering::Release);
            }
        })
        .open_sink_or_fallback()
        .map_err(|error| error.to_string())?;
    sink.log_on_drop(false);
    Ok(sink)
}

fn open_sink(
    requested: Option<&str>,
    lost: &Arc<AtomicBool>,
) -> Result<(MixerDeviceSink, Option<String>), String> {
    let host = rodio::cpal::default_host();
    if let Some(target) = requested.map(str::trim).filter(|name| !name.is_empty()) {
        if let Ok(devices) = host.output_devices() {
            for dev in devices {
                if device_name(&dev).as_deref() == Some(target) {
                    let sink = watched_sink(dev, lost)
                        .map_err(|error| format!("No se pudo abrir «{target}»: {error}"))?;
                    return Ok((sink, Some(target.to_string())));
                }
            }
        }
        return Err(format!("No se encontró el dispositivo «{target}»."));
    }
    // Salida predeterminada y, si falla, la primera que funcione.
    let mut first_error = None;
    if let Some(dev) = host.default_output_device() {
        let name = device_name(&dev);
        match watched_sink(dev, lost) {
            Ok(sink) => return Ok((sink, name)),
            Err(error) => first_error = Some(error),
        }
    }
    if let Ok(devices) = host.output_devices() {
        for dev in devices {
            if is_null_device(&dev) {
                continue;
            }
            let name = device_name(&dev);
            match watched_sink(dev, lost) {
                Ok(sink) => return Ok((sink, name)),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
    }
    Err(format!(
        "No se pudo abrir la salida de audio: {}",
        first_error.unwrap_or_else(|| "no hay dispositivos de salida".into())
    ))
}

fn clean_device_name(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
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
    /// `Some` si la pista va encadenada (gapless) detrás de la actual en el mismo
    /// `Player`; el indicador permite retirarla. `None` si espera en el `Player`
    /// inactivo para un crossfade.
    gapless_cancel: Option<Arc<AtomicBool>>,
}

impl QueuedSlot {
    fn has_started(&self) -> bool {
        self.slot.telemetry.started.load(Ordering::Acquire)
    }
}

struct CrossfadeState {
    outgoing_idx: usize,
    incoming: TrackSlot,
    started_at_remaining: f64,
}

struct EngineRig {
    sink: MixerDeviceSink,
    active_device: Option<String>,
    players: [Player; 2],
    active_idx: usize,
    lost: Arc<AtomicBool>,
}

impl EngineRig {
    fn build(requested_device: Option<&str>) -> Result<Self, String> {
        let lost = Arc::new(AtomicBool::new(false));
        let (sink, active_device) = open_sink(requested_device, &lost)?;
        let players = [
            Player::connect_new(sink.mixer()),
            Player::connect_new(sink.mixer()),
        ];
        Ok(Self {
            sink,
            active_device,
            players,
            active_idx: 0,
            lost,
        })
    }

    /// Abre el dispositivo pedido y, si no está, la salida predeterminada.
    fn build_or_default(requested_device: Option<&str>) -> Result<Self, String> {
        match Self::build(requested_device) {
            Ok(rig) => Ok(rig),
            Err(error) if requested_device.is_some() => Self::build(None).map_err(|_| error),
            Err(error) => Err(error),
        }
    }

    fn active(&self) -> &Player {
        &self.players[self.active_idx]
    }

    fn inactive(&self) -> &Player {
        &self.players[1 - self.active_idx]
    }

    /// Sustituye un reproductor por otro vacío. A diferencia de `Player::clear`,
    /// no espera a que el hilo de salida procese la orden: si el dispositivo se ha
    /// perdido, `clear` se quedaría bloqueado para siempre y con él todo el motor.
    fn reset_player(&mut self, idx: usize) {
        self.players[idx] = Player::connect_new(self.sink.mixer());
    }

    fn reset_inactive(&mut self) {
        self.reset_player(1 - self.active_idx);
    }

    fn reset_all(&mut self) {
        self.reset_player(0);
        self.reset_player(1);
    }

    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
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
    hooks: Arc<parking_lot::Mutex<EngineHooks>>,
) {
    #[cfg(target_os = "ios")]
    configure_ios_audio_session();
    let mut requested_device = clean_device_name(initial.audio_device.as_deref());
    let Some((rig, mut pending)) = open_rig_or_wait(&app, &rx, &mut requested_device) else {
        return;
    };
    let mut engine = Engine {
        app,
        paths,
        dsp,
        hooks,
        rig,
        requested_device,
        volume: 1.0,
        crossfade_secs: initial.crossfade_secs.clamp(0.0, 8.0),
        current: None,
        queued: None,
        crossfade: None,
        ended_pending: false,
        last_playing: false,
        last_recovery: None,
    };

    loop {
        let event = match pending.take() {
            Some(cmd) => Ok(cmd),
            None => match engine.wait_timeout() {
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(ms) => rx.recv_timeout(Duration::from_millis(ms)),
            },
        };
        engine.check_device();
        match event {
            Ok(cmd) => engine.handle(cmd),
            Err(RecvTimeoutError::Timeout) => engine.tick(),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Abre la salida de audio. Si no hay ninguna (PipeWire aún arrancando, sin
/// tarjeta, auriculares desconectados…) responde con error a cada orden y vuelve
/// a intentarlo cuando se pide reproducir o cambiar de dispositivo, en lugar de
/// dejar el motor inservible hasta reiniciar la app.
fn open_rig_or_wait(
    app: &AppHandle,
    rx: &Receiver<AudioCmd>,
    requested: &mut Option<String>,
) -> Option<(EngineRig, Option<AudioCmd>)> {
    let message = match EngineRig::build_or_default(requested.as_deref()) {
        Ok(rig) => return Some((rig, None)),
        Err(message) => message,
    };
    let _ = app.emit("playback-error", serde_json::json!({ "message": message }));
    loop {
        let cmd = rx.recv().ok()?;
        let retry = match &cmd {
            AudioCmd::Play { .. } => true,
            AudioCmd::ApplySettings { settings, .. } => {
                *requested = clean_device_name(settings.audio_device.as_deref());
                true
            }
            _ => false,
        };
        if retry {
            if let Ok(rig) = EngineRig::build_or_default(requested.as_deref()) {
                return Some((rig, Some(cmd)));
            }
        }
        reply_without_device(cmd);
    }
}

fn reply_without_device(cmd: AudioCmd) {
    const NO_DEVICE: &str = "No hay salida de audio disponible.";
    match cmd {
        AudioCmd::Play { reply, .. } => {
            let _ = reply.send(Err(NO_DEVICE.into()));
        }
        AudioCmd::QueueNext { reply, .. }
        | AudioCmd::Pause(reply)
        | AudioCmd::Resume(reply)
        | AudioCmd::Stop(reply)
        | AudioCmd::Seek { reply, .. }
        | AudioCmd::Volume { reply, .. } => {
            let _ = reply.send(Err(NO_DEVICE.into()));
        }
        AudioCmd::ApplySettings { reply, .. } => {
            let _ = reply.send(Err(NO_DEVICE.into()));
        }
        AudioCmd::Query(reply) => {
            let _ = reply.send(PlayerSnapshot {
                error: Some(NO_DEVICE.into()),
                ..Default::default()
            });
        }
        AudioCmd::ClearQueued => {}
    }
}

/// Estado del hilo de audio: salida, pista actual, siguiente y fundido.
struct Engine {
    app: AppHandle,
    paths: Paths,
    dsp: Arc<DspShared>,
    hooks: Arc<parking_lot::Mutex<EngineHooks>>,
    rig: EngineRig,
    requested_device: Option<String>,
    volume: f32,
    crossfade_secs: f32,
    current: Option<TrackSlot>,
    queued: Option<QueuedSlot>,
    crossfade: Option<CrossfadeState>,
    ended_pending: bool,
    last_playing: bool,
    last_recovery: Option<Instant>,
}

impl Engine {
    /// Milisegundos hasta la próxima revisión de transiciones, o `None` si no hay
    /// nada que vigilar (sin pista, en pausa o terminada) y basta con esperar órdenes.
    fn wait_timeout(&self) -> Option<u64> {
        let active = self.rig.active();
        let finished = self.current.is_some()
            && !self.last_playing
            && self.queued.is_none()
            && self.crossfade.is_none()
            && active.empty();
        let idle_or_paused = self.current.is_none()
            || finished
            || (active.is_paused() && !active.empty() && self.crossfade.is_none());
        if idle_or_paused {
            return None;
        }
        Some(if self.crossfade.is_some() {
            35
        } else if let Some(slot) = self.current.as_ref() {
            let rem = (slot.duration - slot.telemetry.elapsed_secs()).max(0.0);
            if self.queued.is_some() && rem < f64::from(self.crossfade_secs) + 1.5 {
                45
            } else {
                140
            }
        } else {
            160
        })
    }

    fn handle(&mut self, cmd: AudioCmd) {
        match cmd {
            AudioCmd::Play { request, reply } => {
                let result = self.play(*request);
                let _ = reply.send(result);
            }
            AudioCmd::QueueNext { request, reply } => {
                let result = self.queue_next(*request);
                let _ = reply.send(result);
            }
            AudioCmd::ClearQueued => self.clear_queued(),
            AudioCmd::Pause(reply) => {
                let _ = reply.send(self.pause());
            }
            AudioCmd::Resume(reply) => {
                let _ = reply.send(self.resume());
            }
            AudioCmd::Stop(reply) => {
                self.stop();
                let _ = reply.send(Ok(()));
            }
            AudioCmd::Seek { position, reply } => {
                let _ = reply.send(self.seek(position));
            }
            AudioCmd::Volume { value, reply } => {
                self.volume = value.clamp(0.0, 2.0);
                if self.crossfade.is_none() {
                    self.rig.active().set_volume(self.volume);
                }
                let _ = reply.send(Ok(()));
            }
            AudioCmd::ApplySettings { settings, reply } => {
                let _ = reply.send(self.apply_settings(settings));
            }
            AudioCmd::Query(reply) => {
                // Revisa transiciones antes del snapshot para informar del estado fresco.
                self.tick();
                let mut snapshot = snapshot_of(
                    &self.rig,
                    self.current.as_ref(),
                    self.queued.as_ref(),
                    self.volume,
                );
                if self.ended_pending {
                    snapshot.ended = true;
                    self.ended_pending = false;
                }
                let _ = reply.send(snapshot);
            }
        }
    }

    fn play(&mut self, request: PlaybackRequest) -> Result<f64, String> {
        self.rig.reset_all();
        self.queued = None;
        self.crossfade = None;
        self.ended_pending = false;
        match decode_and_wrap(&self.paths, &request, &self.dsp) {
            Ok((source, mut duration, telemetry)) => {
                if duration <= 0.0 {
                    duration = request.duration;
                }
                let paused = request.start_paused;
                let start_at = if request.start_position.is_finite() {
                    request.start_position.max(0.0)
                } else {
                    0.0
                };
                let active = self.rig.active();
                active.set_volume(self.volume);
                // En pausa antes de anexar: al restaurar la sesión no se oye ni un
                // instante del principio de la canción antes de saltar a su posición.
                if paused {
                    active.pause();
                }
                active.append(source);
                if start_at > 0.2 {
                    let _ = active.try_seek(Duration::from_secs_f64(start_at));
                }
                if !paused {
                    active.play();
                }
                self.last_playing = true;
                self.current = Some(TrackSlot {
                    id: request.id.clone(),
                    request,
                    duration,
                    telemetry,
                });
                Ok(duration)
            }
            Err(error) => {
                self.current = None;
                self.last_playing = false;
                let _ = self
                    .app
                    .emit("playback-error", serde_json::json!({ "message": error }));
                Err(error)
            }
        }
    }

    fn queue_next(&mut self, request: PlaybackRequest) -> Result<(), String> {
        // Una gapless que ya empezó a sonar pasa a ser la actual antes de tocar la cola.
        self.tick();
        let Some(current_duration) = self.current.as_ref().map(|slot| slot.duration) else {
            return Ok(());
        };
        if self.crossfade.is_some() {
            // Durante un fundido la siguiente ya está sonando; se encola al terminar.
            return Ok(());
        }
        if self
            .queued
            .as_ref()
            .is_some_and(|q| q.slot.id == request.id)
        {
            return Ok(());
        }
        // Lo que estuviera encolado antes ya no es la siguiente canción.
        self.retire_queued();

        let (source, mut duration, telemetry) = decode_and_wrap(&self.paths, &request, &self.dsp)?;
        if duration <= 0.0 {
            duration = request.duration;
        }
        let slot = TrackSlot {
            id: request.id.clone(),
            request,
            duration,
            telemetry,
        };
        let use_crossfade =
            self.crossfade_secs >= 0.25 && current_duration > f64::from(self.crossfade_secs) + 1.5;
        if use_crossfade {
            self.rig.reset_inactive();
            let incoming = self.rig.inactive();
            incoming.pause();
            incoming.set_volume(0.0);
            incoming.append(source);
            self.queued = Some(QueuedSlot {
                slot,
                gapless_cancel: None,
            });
        } else {
            let cancel = Arc::new(AtomicBool::new(false));
            self.rig
                .active()
                .append(Cancellable::new(source, cancel.clone()));
            self.queued = Some(QueuedSlot {
                slot,
                gapless_cancel: Some(cancel),
            });
        }
        Ok(())
    }

    /// Retira la pista encolada: la gapless se cancela dentro de la cola de rodio
    /// y la del crossfade se descarta junto con el `Player` inactivo.
    fn retire_queued(&mut self) {
        let Some(queued) = self.queued.take() else {
            return;
        };
        match queued.gapless_cancel.as_ref() {
            Some(cancel) => {
                if queued.has_started() {
                    // Ya suena: cortarla dejaría silencio. Se promociona como actual.
                    self.last_playing = true;
                    self.promote(queued.slot, "gapless");
                } else {
                    cancel.store(true, Ordering::Release);
                }
            }
            None => self.rig.reset_inactive(),
        }
    }

    fn clear_queued(&mut self) {
        self.tick();
        self.retire_queued();
        if let Some(cf) = self.crossfade.take() {
            self.abort_crossfade(cf);
        }
    }

    /// Cancela un fundido en curso y deja sonar la pista saliente a su volumen.
    fn abort_crossfade(&mut self, cf: CrossfadeState) {
        self.rig.reset_player(1 - cf.outgoing_idx);
        self.rig.active_idx = cf.outgoing_idx;
        self.rig.active().set_volume(self.volume);
    }

    fn pause(&mut self) -> Result<(), String> {
        if self.rig.active().empty() && self.crossfade.is_none() {
            return Err("No hay una pista sonando.".into());
        }
        self.rig.players[0].pause();
        self.rig.players[1].pause();
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        if self.rig.active().empty() && self.crossfade.is_none() {
            return Err("La pista ha terminado.".into());
        }
        self.rig.active().play();
        if self.crossfade.is_some() {
            self.rig.inactive().play();
        }
        Ok(())
    }

    fn stop(&mut self) {
        self.rig.reset_all();
        self.current = None;
        self.queued = None;
        self.crossfade = None;
        self.ended_pending = false;
        self.last_playing = false;
    }

    fn seek(&mut self, position: f64) -> Result<(), String> {
        if let Some(cf) = self.crossfade.take() {
            self.abort_crossfade(cf);
        }
        if self.current.is_none() || self.rig.active().empty() {
            // rodio guardaría la orden y la aplicaría a la próxima pista que se anexe:
            // otra canción empezaría a mitad.
            return Err("La pista ha terminado.".into());
        }
        let target = Duration::from_secs_f64(if position.is_finite() {
            position.max(0.0)
        } else {
            0.0
        });
        self.rig
            .active()
            .try_seek(target)
            .map_err(|error| format!("No se pudo avanzar: {error}"))?;
        self.ended_pending = false;
        self.last_playing = !self.rig.active().empty();
        Ok(())
    }

    fn apply_settings(&mut self, settings: AudioSettings) -> Result<Option<String>, String> {
        self.crossfade_secs = settings.crossfade_secs.clamp(0.0, 8.0);
        let next_device = clean_device_name(settings.audio_device.as_deref());
        if next_device == self.requested_device {
            return Ok(self.rig.active_device.clone());
        }
        let new_rig = EngineRig::build(next_device.as_deref())?;
        self.requested_device = next_device;
        let paused = self.rig.active().is_paused();
        self.move_to_rig(new_rig, paused);
        Ok(self.rig.active_device.clone())
    }

    /// Cambia de salida conservando la pista actual y su posición.
    fn move_to_rig(&mut self, new_rig: EngineRig, paused: bool) {
        let previous = self.current.take();
        let position = previous
            .as_ref()
            .map(|slot| slot.telemetry.elapsed_secs())
            .unwrap_or(0.0);
        // La salida anterior se suelta sin `clear`: si se perdió, no volvería nunca.
        self.rig = new_rig;
        self.queued = None;
        self.crossfade = None;
        self.ended_pending = false;
        self.last_playing = false;
        let Some(slot) = previous else {
            return;
        };
        let Ok((source, duration, telemetry)) =
            decode_and_wrap(&self.paths, &slot.request, &self.dsp)
        else {
            return;
        };
        let active = self.rig.active();
        active.set_volume(self.volume);
        if paused {
            active.pause();
        }
        active.append(source);
        if position > 0.2 {
            let _ = active.try_seek(Duration::from_secs_f64(position));
        }
        if !paused {
            active.play();
        }
        self.last_playing = true;
        self.current = Some(TrackSlot {
            id: slot.id,
            request: slot.request,
            duration: if duration > 0.0 {
                duration
            } else {
                slot.duration
            },
            telemetry,
        });
    }

    /// Si la salida se ha perdido, abre otra (la pedida o la predeterminada) y
    /// deja la pista en pausa en el mismo punto, como hace un móvil al desconectar
    /// los auriculares: seguir sonando de golpe por los altavoces sería peor.
    fn check_device(&mut self) {
        if !self.rig.is_lost() {
            return;
        }
        if self
            .last_recovery
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        self.last_recovery = Some(Instant::now());
        let Ok(new_rig) = EngineRig::build_or_default(self.requested_device.as_deref()) else {
            return;
        };
        let was_playing =
            self.current.is_some() && !self.rig.active().empty() && !self.rig.active().is_paused();
        let device = new_rig.active_device.clone();
        self.move_to_rig(new_rig, true);
        let position = self
            .current
            .as_ref()
            .map(|slot| slot.telemetry.elapsed_secs())
            .unwrap_or(0.0);
        self.notify_stopped(position, None);
        if was_playing {
            let name = device.unwrap_or_else(|| "la salida predeterminada".into());
            let _ = self.app.emit(
                "playback-error",
                serde_json::json!({
                    "message": format!(
                        "Se desconectó la salida de audio. Davusic ha pausado la música; pulsa play para seguir en «{name}»."
                    ),
                }),
            );
        }
    }

    /// Avisa de que otra pista pasa a ser la actual sin intervención del usuario.
    fn promote(&mut self, slot: TrackSlot, mode: &str) {
        let _ = self.app.emit(
            "playback-advanced",
            serde_json::json!({ "track_id": slot.id, "duration": slot.duration, "mode": mode }),
        );
        let hook = self.hooks.lock().advanced.clone();
        if let Some(hook) = hook {
            hook(&slot.request, slot.duration);
        }
        self.current = Some(slot);
    }

    /// Avisa de que la reproducción se ha detenido sola en `position`.
    fn notify_stopped(&self, position: f64, ended: Option<&str>) {
        let hook = self.hooks.lock().stopped.clone();
        if let Some(hook) = hook {
            hook(position, ended);
        }
    }

    /// Revisa transiciones: progreso del crossfade, arranque de la gapless o del
    /// fundido, y fin natural de la pista.
    fn tick(&mut self) {
        // 1. Fundido en curso entre la saliente y la entrante.
        if let Some(cf) = self.crossfade.as_ref() {
            let out_idx = cf.outgoing_idx;
            let in_elapsed = cf.incoming.telemetry.elapsed_secs();
            let total_fade = cf.started_at_remaining.max(0.25);
            let progress = (in_elapsed / total_fade).clamp(0.0, 1.0) as f32;
            let angle = progress * std::f32::consts::FRAC_PI_2;
            let out_player = &self.rig.players[out_idx];
            let in_player = &self.rig.players[1 - out_idx];
            out_player.set_volume(angle.cos() * self.volume);
            in_player.set_volume(angle.sin() * self.volume);
            if progress >= 1.0 || out_player.empty() {
                let Some(cf) = self.crossfade.take() else {
                    return;
                };
                self.rig.reset_player(out_idx);
                self.rig.active_idx = 1 - out_idx;
                self.rig.active().set_volume(self.volume);
                self.last_playing = !self.rig.active().empty();
                self.promote(cf.incoming, "crossfade");
            }
            return;
        }

        // 2. ¿Arrancó la gapless encadenada o toca empezar el fundido?
        if let (Some(cur), Some(queued)) = (self.current.as_ref(), self.queued.as_ref()) {
            if queued.gapless_cancel.is_some() {
                if queued.has_started() {
                    if let Some(queued) = self.queued.take() {
                        self.last_playing = true;
                        self.promote(queued.slot, "gapless");
                    }
                    return;
                }
            } else if self.crossfade_secs >= 0.25 && !self.rig.active().is_paused() {
                let elapsed = cur.telemetry.elapsed_secs();
                let remaining = cur.duration - elapsed;
                if cur.duration > 0.0
                    && remaining > 0.12
                    && remaining <= f64::from(self.crossfade_secs)
                {
                    let Some(queued) = self.queued.take() else {
                        return;
                    };
                    let out_idx = self.rig.active_idx;
                    let in_player = &self.rig.players[1 - out_idx];
                    in_player.set_volume(0.0);
                    in_player.play();
                    self.crossfade = Some(CrossfadeState {
                        outgoing_idx: out_idx,
                        incoming: queued.slot,
                        started_at_remaining: remaining.max(0.25),
                    });
                    return;
                }
            }
        }

        // 3. Fin natural sin siguiente pista.
        if let Some(cur) = self.current.as_ref() {
            let empty = self.rig.active().empty();
            let playing = !empty && !self.rig.active().is_paused();
            if empty && self.last_playing {
                self.ended_pending = true;
                self.last_playing = false;
                let duration = cur.duration;
                let _ = self.app.emit(
                    "playback-ended",
                    serde_json::json!({ "track_id": cur.id, "duration": duration }),
                );
                let ended = cur.id.clone();
                self.notify_stopped(duration, Some(&ended));
            } else if playing {
                self.last_playing = true;
            }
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

    fn mono(value: f32, samples: usize) -> rodio::buffer::SamplesBuffer {
        rodio::buffer::SamplesBuffer::new(
            ChannelCount::new(1).unwrap(),
            SampleRate::new(1_000).unwrap(),
            vec![value; samples],
        )
    }

    fn count_close(samples: &[f32], value: f32) -> usize {
        samples
            .iter()
            .filter(|s| (**s - value).abs() < 1e-6)
            .count()
    }

    #[test]
    fn cancelled_source_reports_exhaustion() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut source = Cancellable::new(mono(0.5, 8), flag.clone());
        assert_eq!(source.next(), Some(0.5));
        assert!(!source.is_exhausted());
        flag.store(true, Ordering::Release);
        assert_eq!(source.next(), None);
        assert!(source.is_exhausted());
        assert_eq!(source.size_hint(), (0, Some(0)));
    }

    #[test]
    fn cancelled_gapless_track_is_skipped_by_the_player_queue() {
        // Gapless: la actual, la siguiente encadenada detrás y otra más.
        let (player, mut output) = Player::new();
        let cancel = Arc::new(AtomicBool::new(false));
        player.append(mono(0.25, 40));
        player.append(Cancellable::new(mono(0.5, 40), cancel.clone()));
        player.append(mono(0.75, 40));
        // El usuario reordena la cola mientras suena la primera.
        assert_eq!(
            count_close(&output.by_ref().take(10).collect::<Vec<_>>(), 0.25),
            10
        );
        cancel.store(true, Ordering::Release);
        let heard: Vec<f32> = output.by_ref().take(400).collect();
        assert_eq!(count_close(&heard, 0.5), 0, "sonó la pista retirada");
        assert_eq!(count_close(&heard, 0.25), 30);
        assert_eq!(count_close(&heard, 0.75), 40);
        drop(player);
    }

    #[test]
    fn uncancelled_gapless_track_plays_seamlessly() {
        let (player, mut output) = Player::new();
        let cancel = Arc::new(AtomicBool::new(false));
        player.append(mono(0.25, 20));
        player.append(Cancellable::new(mono(0.5, 20), cancel));
        let heard: Vec<f32> = output.by_ref().take(40).collect();
        assert_eq!(count_close(&heard[..20], 0.25), 20);
        assert_eq!(count_close(&heard[20..], 0.5), 20);
        drop(player);
    }
}
