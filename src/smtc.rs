// Controles multimedia del sistema en Windows (System Media Transport Controls):
// teclas multimedia del teclado, el panel multimedia de Windows 10/11 junto al
// volumen, la pantalla de bloqueo y los botones de los auriculares Bluetooth.
//
// Misma API que MPRIS en Linux (`mpris.rs`): la interfaz recibe las órdenes como
// eventos `mpris-action` y el resto del backend no necesita saber la plataforma.
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};
use windows::core::{factory, Interface, HSTRING};
use windows::Foundation::{TimeSpan, TypedEventHandler, Uri};
use windows::Media::{
    AutoRepeatModeChangeRequestedEventArgs, MediaPlaybackAutoRepeatMode, MediaPlaybackStatus,
    MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
    ShuffleEnabledChangeRequestedEventArgs, SystemMediaTransportControls,
    SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::Storage::{IStorageFile, StorageFile};
use windows::Win32::System::WinRT::{
    ISystemMediaTransportControlsInterop, RoInitialize, RO_INIT_MULTITHREADED,
};

use crate::audio::AudioHandle;

#[derive(Clone)]
pub struct MediaControls {
    tx: Option<Sender<Cmd>>,
}

enum Cmd {
    Metadata {
        title: String,
        artist: String,
        album: String,
        duration: f64,
        art: Option<String>,
    },
    Status(bool),
    Sync {
        playing: bool,
        position: f64,
    },
    Seeked(f64),
    Modes {
        repeat: String,
        shuffle: bool,
    },
    Clear,
}

impl MediaControls {
    pub fn spawn(app: AppHandle, _audio: AudioHandle) -> Self {
        // Se crea en el hilo de `setup` (el de la ventana); después lo actualiza un
        // hilo propio: los objetos SMTC son ágiles y se pueden usar desde él.
        let controls = match create(&app) {
            Ok(controls) => controls,
            Err(error) => {
                eprintln!("Davusic: controles multimedia de Windows no disponibles: {error}");
                return Self { tx: None };
            }
        };
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("davusic-smtc".into())
            .spawn(move || worker(controls, rx))
            .is_ok();
        Self {
            tx: spawned.then_some(tx),
        }
    }

    pub fn update_track(
        &self,
        _id: &str,
        title: &str,
        artist: &str,
        album: &str,
        duration: f64,
        art: Option<String>,
    ) {
        self.send(Cmd::Metadata {
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            duration,
            art,
        });
    }

    pub fn set_playing(&self, playing: bool) {
        self.send(Cmd::Status(playing));
    }

    pub fn sync(&self, playing: bool, seconds: f64) {
        self.send(Cmd::Sync {
            playing,
            position: seconds,
        });
    }

    pub fn seeked(&self, seconds: f64) {
        self.send(Cmd::Seeked(seconds));
    }

    pub fn set_modes(&self, repeat: &str, shuffle: bool) {
        self.send(Cmd::Modes {
            repeat: repeat.to_string(),
            shuffle,
        });
    }

    /// Windows no muestra el volumen de la app en estos controles.
    pub fn set_volume(&self, _value: f64) {}

    pub fn clear(&self) {
        self.send(Cmd::Clear);
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }
}

fn win<T>(result: windows::core::Result<T>) -> Result<T, String> {
    result.map_err(|error| error.message().to_string())
}

fn emit_action(app: &AppHandle, payload: serde_json::Value) {
    let _ = app.emit("mpris-action", payload);
}

fn seconds_from(span: TimeSpan) -> f64 {
    span.Duration as f64 / 10_000_000.0
}

fn span_from(seconds: f64) -> TimeSpan {
    let seconds = if seconds.is_finite() {
        seconds.max(0.0)
    } else {
        0.0
    };
    TimeSpan {
        Duration: (seconds * 10_000_000.0) as i64,
    }
}

fn create(app: &AppHandle) -> Result<SystemMediaTransportControls, String> {
    let window = app
        .get_webview_window("main")
        .ok_or("no hay ventana principal")?;
    let hwnd = window.hwnd().map_err(|error| error.to_string())?;
    let interop: ISystemMediaTransportControlsInterop = win(factory::<
        SystemMediaTransportControls,
        ISystemMediaTransportControlsInterop,
    >())?;
    // SAFETY: `hwnd` es la ventana principal de Davusic, viva durante toda la app.
    let controls: SystemMediaTransportControls = win(unsafe { interop.GetForWindow(hwnd) })?;
    // Se activan al cargar la primera canción.
    win(controls.SetIsEnabled(false))?;
    win(controls.SetIsPlayEnabled(true))?;
    win(controls.SetIsPauseEnabled(true))?;
    win(controls.SetIsStopEnabled(true))?;
    win(controls.SetIsNextEnabled(true))?;
    win(controls.SetIsPreviousEnabled(true))?;
    win(controls
        .DisplayUpdater()
        .and_then(|updater| updater.SetType(MediaPlaybackType::Music)))?;

    let handle = app.clone();
    win(controls.ButtonPressed(&TypedEventHandler::<
        SystemMediaTransportControls,
        SystemMediaTransportControlsButtonPressedEventArgs,
    >::new(move |_, args| {
        let button = args.ok()?.Button()?;
        let action = if button == SystemMediaTransportControlsButton::Play {
            "play"
        } else if button == SystemMediaTransportControlsButton::Pause {
            "pause"
        } else if button == SystemMediaTransportControlsButton::Stop {
            "stop"
        } else if button == SystemMediaTransportControlsButton::Next {
            "next"
        } else if button == SystemMediaTransportControlsButton::Previous {
            "previous"
        } else {
            return Ok(());
        };
        emit_action(&handle, serde_json::json!({ "action": action }));
        Ok(())
    })))?;

    let handle = app.clone();
    win(
        controls.PlaybackPositionChangeRequested(&TypedEventHandler::<
            SystemMediaTransportControls,
            PlaybackPositionChangeRequestedEventArgs,
        >::new(move |_, args| {
            let position = seconds_from(args.ok()?.RequestedPlaybackPosition()?);
            emit_action(
                &handle,
                serde_json::json!({ "action": "seek", "position": position }),
            );
            Ok(())
        })),
    )?;

    let handle = app.clone();
    win(controls.ShuffleEnabledChangeRequested(&TypedEventHandler::<
        SystemMediaTransportControls,
        ShuffleEnabledChangeRequestedEventArgs,
    >::new(move |_, args| {
        let shuffle = args.ok()?.RequestedShuffleEnabled()?;
        let action = if shuffle { "shuffle-on" } else { "shuffle-off" };
        emit_action(&handle, serde_json::json!({ "action": action }));
        Ok(())
    })))?;

    let handle = app.clone();
    win(controls.AutoRepeatModeChangeRequested(&TypedEventHandler::<
        SystemMediaTransportControls,
        AutoRepeatModeChangeRequestedEventArgs,
    >::new(move |_, args| {
        let mode = args.ok()?.RequestedAutoRepeatMode()?;
        let action = if mode == MediaPlaybackAutoRepeatMode::Track {
            "loop-one"
        } else if mode == MediaPlaybackAutoRepeatMode::List {
            "loop-all"
        } else {
            "loop-off"
        };
        emit_action(&handle, serde_json::json!({ "action": action }));
        Ok(())
    })))?;

    Ok(controls)
}

/// Carátula: URL remota (YouTube, Spotify) o archivo local de la caché.
fn thumbnail(art: &str) -> Option<RandomAccessStreamReference> {
    if art.starts_with("https://") || art.starts_with("http://") {
        let uri = Uri::CreateUri(&HSTRING::from(art)).ok()?;
        return RandomAccessStreamReference::CreateFromUri(&uri).ok();
    }
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(art))
        .ok()?
        .join()
        .ok()?;
    let file: IStorageFile = file.cast().ok()?;
    RandomAccessStreamReference::CreateFromFile(&file).ok()
}

struct Timeline {
    duration: f64,
    position: f64,
    published_at: Option<Instant>,
}

fn publish_timeline(
    controls: &SystemMediaTransportControls,
    timeline: &mut Timeline,
) -> windows::core::Result<()> {
    if timeline.duration <= 0.0 {
        return Ok(());
    }
    let end = span_from(timeline.duration);
    let props = SystemMediaTransportControlsTimelineProperties::new()?;
    props.SetStartTime(TimeSpan::default())?;
    props.SetMinSeekTime(TimeSpan::default())?;
    props.SetEndTime(end)?;
    props.SetMaxSeekTime(end)?;
    props.SetPosition(span_from(timeline.position.min(timeline.duration)))?;
    controls.UpdateTimelineProperties(&props)?;
    timeline.published_at = Some(Instant::now());
    Ok(())
}

fn worker(controls: SystemMediaTransportControls, rx: Receiver<Cmd>) {
    // Hilo propio en el apartamento multihilo de WinRT: aquí se pueden esperar
    // operaciones asíncronas (abrir la carátula) sin bloquear la ventana.
    // SAFETY: inicialización estándar de WinRT para este hilo.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let mut playing: Option<bool> = None;
    let mut timeline = Timeline {
        duration: 0.0,
        position: 0.0,
        published_at: None,
    };
    loop {
        let cmd = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let _ = handle(&controls, cmd, &mut playing, &mut timeline);
    }
}

fn set_status(
    controls: &SystemMediaTransportControls,
    playing: &mut Option<bool>,
    now: bool,
) -> windows::core::Result<()> {
    if *playing == Some(now) {
        return Ok(());
    }
    *playing = Some(now);
    controls.SetPlaybackStatus(if now {
        MediaPlaybackStatus::Playing
    } else {
        MediaPlaybackStatus::Paused
    })
}

fn handle(
    controls: &SystemMediaTransportControls,
    cmd: Cmd,
    playing: &mut Option<bool>,
    timeline: &mut Timeline,
) -> windows::core::Result<()> {
    match cmd {
        Cmd::Metadata {
            title,
            artist,
            album,
            duration,
            art,
        } => {
            controls.SetIsEnabled(true)?;
            let updater = controls.DisplayUpdater()?;
            updater.SetType(MediaPlaybackType::Music)?;
            let music = updater.MusicProperties()?;
            music.SetTitle(&HSTRING::from(title.as_str()))?;
            music.SetArtist(&HSTRING::from(artist.as_str()))?;
            music.SetAlbumTitle(&HSTRING::from(album.as_str()))?;
            match art.as_deref().and_then(thumbnail) {
                Some(stream) => updater.SetThumbnail(&stream)?,
                None => updater.SetThumbnail(None::<&RandomAccessStreamReference>)?,
            }
            updater.Update()?;
            *playing = None;
            set_status(controls, playing, true)?;
            timeline.duration = duration;
            timeline.position = 0.0;
            publish_timeline(controls, timeline)?;
        }
        Cmd::Status(now) => set_status(controls, playing, now)?,
        Cmd::Sync {
            playing: now,
            position,
        } => {
            set_status(controls, playing, now)?;
            timeline.position = position;
            // El panel de Windows interpola la posición: basta con corregirla de
            // vez en cuando en lugar de en cada sondeo de la interfaz.
            let stale = timeline
                .published_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(5));
            if stale {
                publish_timeline(controls, timeline)?;
            }
        }
        Cmd::Seeked(position) => {
            timeline.position = position;
            publish_timeline(controls, timeline)?;
        }
        Cmd::Modes { repeat, shuffle } => {
            controls.SetShuffleEnabled(shuffle)?;
            controls.SetAutoRepeatMode(match repeat.as_str() {
                "one" => MediaPlaybackAutoRepeatMode::Track,
                "all" => MediaPlaybackAutoRepeatMode::List,
                _ => MediaPlaybackAutoRepeatMode::None,
            })?;
        }
        Cmd::Clear => {
            *playing = None;
            timeline.duration = 0.0;
            timeline.position = 0.0;
            timeline.published_at = None;
            controls.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
            controls.DisplayUpdater()?.ClearAll()?;
            controls.SetIsEnabled(false)?;
        }
    }
    Ok(())
}
