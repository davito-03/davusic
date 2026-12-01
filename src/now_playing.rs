// Controles multimedia de iOS: «Reproduciendo» en la pantalla de bloqueo y en el
// Centro de control (con carátula), botones de auriculares, AirPods y CarPlay, e
// interrupciones de la sesión de audio: una llamada, Siri o una alarma pausan la
// música y, si iOS lo indica, la reanudan; quitar los auriculares la pausa en
// lugar de pasar el sonido al altavoz.
//
// Misma API que MPRIS en Linux (`mpris.rs`) y SMTC en Windows (`smtc.rs`).
//
// Con la app en segundo plano iOS puede suspender el proceso del WebView aunque el
// audio nativo siga sonando: por eso reproducir, pausar y saltar a una posición
// los resuelve el motor nativo directamente y la interfaz solo se pone al día
// (eventos `mpris-action` con `handled: true`). Siguiente y anterior dependen de
// la cola de la interfaz y se le envían tal cual.
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, AnyThread};
use objc2_avf_audio::{
    AVAudioSession, AVAudioSessionInterruptionNotification, AVAudioSessionInterruptionOptionKey,
    AVAudioSessionInterruptionTypeKey, AVAudioSessionRouteChangeNotification,
    AVAudioSessionRouteChangeReasonKey,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{
    NSData, NSDictionary, NSMutableDictionary, NSNotification, NSNotificationCenter, NSNumber,
    NSString,
};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemArtwork, MPMediaItemPropertyAlbumTitle,
    MPMediaItemPropertyArtist, MPMediaItemPropertyArtwork, MPMediaItemPropertyPlaybackDuration,
    MPMediaItemPropertyTitle, MPNowPlayingInfoCenter, MPNowPlayingInfoPropertyElapsedPlaybackTime,
    MPNowPlayingInfoPropertyPlaybackRate, MPRemoteCommand, MPRemoteCommandCenter,
    MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};
use tauri::{AppHandle, Emitter};

use crate::audio::AudioHandle;

/// Valores de `AVAudioSessionInterruptionType`, `AVAudioSessionInterruptionOptions`
/// y `AVAudioSessionRouteChangeReason` (AVFAudio).
const INTERRUPTION_BEGAN: u64 = 1;
const INTERRUPTION_SHOULD_RESUME: u64 = 1;
const ROUTE_OLD_DEVICE_UNAVAILABLE: u64 = 2;

/// Carátulas más grandes no se descargan (la pantalla de bloqueo no las necesita).
const MAX_ARTWORK_BYTES: usize = 6 * 1024 * 1024;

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
    Artwork {
        key: String,
        bytes: Option<Arc<Vec<u8>>>,
    },
    Status(bool),
    Sync {
        playing: bool,
        position: f64,
    },
    Seeked(f64),
    Clear,
}

impl MediaControls {
    pub fn spawn(app: AppHandle, audio: AudioHandle) -> Self {
        let (tx, rx) = channel();
        {
            let app = app.clone();
            let main_app = app.clone();
            let audio = audio.clone();
            let tx = tx.clone();
            // MediaPlayer y las notificaciones se configuran en el hilo principal.
            let _ = main_app.run_on_main_thread(move || {
                register_remote_commands(&app, &audio, &tx);
                observe_audio_session(&app, &audio, &tx);
            });
        }
        let worker_tx = tx.clone();
        let spawned = std::thread::Builder::new()
            .name("davusic-now-playing".into())
            .spawn(move || worker(app, rx, worker_tx))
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

    /// iOS no muestra repetición ni aleatorio de apps de terceros en estos controles.
    pub fn set_modes(&self, _repeat: &str, _shuffle: bool) {}

    /// El volumen lo controlan los botones del dispositivo.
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

fn emit_action(app: &AppHandle, payload: serde_json::Value) {
    let _ = app.emit("mpris-action", payload);
}

/// Reproducir o pausar desde la pantalla de bloqueo, los auriculares o una
/// interrupción: lo hace el motor nativo y la interfaz se entera después.
fn native_play_pause(
    app: &AppHandle,
    audio: &AudioHandle,
    tx: &Sender<Cmd>,
    action: &str,
) -> MPRemoteCommandHandlerStatus {
    let snapshot = audio.snapshot();
    if snapshot.track_id.is_empty() {
        // Sin pista en el motor nativo (por ejemplo, un archivo del dispositivo que
        // suena en el WebView): decide la interfaz.
        emit_action(app, serde_json::json!({ "action": action }));
        return MPRemoteCommandHandlerStatus::Success;
    }
    let play = match action {
        "play" => true,
        "pause" => false,
        _ => !snapshot.playing,
    };
    let result = if play { audio.resume() } else { audio.pause() };
    match result {
        Ok(()) => {
            let _ = tx.send(Cmd::Status(play));
            emit_action(
                app,
                serde_json::json!({ "action": if play { "play" } else { "pause" }, "handled": true }),
            );
        }
        // Por ejemplo, la canción ya terminó: la interfaz sabe volver a empezar.
        Err(_) => emit_action(app, serde_json::json!({ "action": action })),
    }
    MPRemoteCommandHandlerStatus::Success
}

fn add_handler(
    command: &MPRemoteCommand,
    handler: impl Fn(&MPRemoteCommandEvent) -> MPRemoteCommandHandlerStatus + 'static,
) {
    let block = RcBlock::new(
        move |event: NonNull<MPRemoteCommandEvent>| -> MPRemoteCommandHandlerStatus {
            // SAFETY: iOS pasa un evento válido durante la llamada.
            handler(unsafe { event.as_ref() })
        },
    );
    // SAFETY: API de MediaPlayer en el hilo principal; el centro de órdenes
    // conserva el bloque mientras exista el destino.
    unsafe {
        command.setEnabled(true);
        let _ = command.addTargetWithHandler(&block);
    }
}

fn register_remote_commands(app: &AppHandle, audio: &AudioHandle, tx: &Sender<Cmd>) {
    // SAFETY: singleton de MediaPlayer usado en el hilo principal.
    let center = unsafe { MPRemoteCommandCenter::sharedCommandCenter() };
    // SAFETY: accesores de solo lectura del centro de órdenes.
    let play_pause: [(Retained<MPRemoteCommand>, &'static str); 3] = unsafe {
        [
            (center.playCommand(), "play"),
            (center.pauseCommand(), "pause"),
            (center.togglePlayPauseCommand(), "playpause"),
        ]
    };
    for (command, action) in play_pause {
        let (app, audio, tx) = (app.clone(), audio.clone(), tx.clone());
        add_handler(&command, move |_| {
            native_play_pause(&app, &audio, &tx, action)
        });
    }
    // SAFETY: como arriba.
    let next = unsafe { center.nextTrackCommand() };
    {
        let app = app.clone();
        add_handler(&next, move |_| {
            // Con la lista que dejó la interfaz el motor salta solo, aunque iOS
            // tenga suspendido el WebView; si no, decide la interfaz.
            if !crate::skip_to_next_natively(&app) {
                emit_action(&app, serde_json::json!({ "action": "next" }));
            }
            MPRemoteCommandHandlerStatus::Success
        });
    }
    // SAFETY: como arriba.
    let previous = unsafe { center.previousTrackCommand() };
    {
        let (app, audio, tx) = (app.clone(), audio.clone(), tx.clone());
        add_handler(&previous, move |_| {
            // Como en la interfaz: pasados 3 s, «anterior» vuelve al principio.
            let snapshot = audio.snapshot();
            if !snapshot.track_id.is_empty() && snapshot.position > 3.0 && audio.seek(0.0).is_ok() {
                let _ = tx.send(Cmd::Seeked(0.0));
                emit_action(
                    &app,
                    serde_json::json!({ "action": "seek", "position": 0.0, "handled": true }),
                );
            } else {
                emit_action(&app, serde_json::json!({ "action": "previous" }));
            }
            MPRemoteCommandHandlerStatus::Success
        });
    }
    // SAFETY: como arriba.
    let position = unsafe { center.changePlaybackPositionCommand() };
    let (app, audio, tx) = (app.clone(), audio.clone(), tx.clone());
    add_handler(&position, move |event| {
        // SAFETY: esta orden siempre envía un MPChangePlaybackPositionCommandEvent.
        let seconds = unsafe {
            let event = &*(event as *const MPRemoteCommandEvent
                as *const MPChangePlaybackPositionCommandEvent);
            event.positionTime()
        };
        if audio.seek(seconds).is_ok() {
            let _ = tx.send(Cmd::Seeked(seconds));
            emit_action(
                &app,
                serde_json::json!({ "action": "seek", "position": seconds, "handled": true }),
            );
        } else {
            emit_action(
                &app,
                serde_json::json!({ "action": "seek", "position": seconds }),
            );
        }
        MPRemoteCommandHandlerStatus::Success
    });
}

/// Número de `userInfo` de una notificación de AVAudioSession.
fn user_info_number(notification: &NSNotification, key: Option<&NSString>) -> Option<u64> {
    let key = key?;
    let info = notification.userInfo()?;
    let value = info.objectForKey(key)?;
    let number = value.downcast::<NSNumber>().ok()?;
    Some(number.as_u64())
}

fn reactivate_session() {
    // SAFETY: singleton del sistema; iOS desactiva la sesión durante una interrupción.
    unsafe {
        let _ = AVAudioSession::sharedInstance().setActive_error(true);
    }
}

fn observe(name: Option<&'static NSString>, handler: impl Fn(&NSNotification) + 'static) {
    let Some(name) = name else {
        return;
    };
    let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
        // SAFETY: la notificación es válida durante la llamada.
        handler(unsafe { notification.as_ref() });
    });
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: sin cola, el bloque se ejecuta en el hilo que publica la
    // notificación; solo usa canales y el motor de audio, que son seguros entre hilos.
    unsafe {
        let _ = center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block);
    }
}

fn observe_audio_session(app: &AppHandle, audio: &AudioHandle, tx: &Sender<Cmd>) {
    let resume_after = Arc::new(AtomicBool::new(false));
    {
        let (app, audio, tx) = (app.clone(), audio.clone(), tx.clone());
        // SAFETY: constantes de AVFAudio.
        let (name, type_key, option_key) = unsafe {
            (
                AVAudioSessionInterruptionNotification,
                AVAudioSessionInterruptionTypeKey,
                AVAudioSessionInterruptionOptionKey,
            )
        };
        observe(name, move |notification| {
            let Some(kind) = user_info_number(notification, type_key) else {
                return;
            };
            if kind == INTERRUPTION_BEGAN {
                // Llamada, Siri, alarma… El sistema ya silenció la salida.
                let was_playing = audio.snapshot().playing;
                resume_after.store(was_playing, Ordering::SeqCst);
                if was_playing && audio.pause().is_ok() {
                    let _ = tx.send(Cmd::Status(false));
                    emit_action(
                        &app,
                        serde_json::json!({ "action": "pause", "handled": true }),
                    );
                }
                return;
            }
            reactivate_session();
            let options = user_info_number(notification, option_key).unwrap_or(0);
            let resume = options & INTERRUPTION_SHOULD_RESUME != 0;
            if resume_after.swap(false, Ordering::SeqCst) && resume && audio.resume().is_ok() {
                let _ = tx.send(Cmd::Status(true));
                emit_action(
                    &app,
                    serde_json::json!({ "action": "play", "handled": true }),
                );
            }
        });
    }
    {
        let (app, audio, tx) = (app.clone(), audio.clone(), tx.clone());
        // SAFETY: constantes de AVFAudio.
        let (name, reason_key) = unsafe {
            (
                AVAudioSessionRouteChangeNotification,
                AVAudioSessionRouteChangeReasonKey,
            )
        };
        observe(name, move |notification| {
            // Auriculares desconectados: pausar, como hacen las apps de música de iOS.
            if user_info_number(notification, reason_key) != Some(ROUTE_OLD_DEVICE_UNAVAILABLE) {
                return;
            }
            if audio.snapshot().playing && audio.pause().is_ok() {
                let _ = tx.send(Cmd::Status(false));
                emit_action(
                    &app,
                    serde_json::json!({ "action": "pause", "handled": true }),
                );
            }
        });
    }
}

/// Lo que se muestra en «Reproduciendo». Solo datos de Rust: los objetos de
/// Objective-C se crean en el hilo principal al publicarlo.
#[derive(Clone)]
struct NowPlaying {
    title: String,
    artist: String,
    album: String,
    duration: f64,
    position: f64,
    playing: bool,
    art_key: String,
    artwork: Option<Arc<Vec<u8>>>,
}

fn load_artwork(art: &str) -> Option<Vec<u8>> {
    if art.starts_with("https://") || art.starts_with("http://") {
        let client = crate::net::blocking_client().ok()?;
        let response = client.get(art).send().ok()?.error_for_status().ok()?;
        let bytes = response.bytes().ok()?;
        return (bytes.len() <= MAX_ARTWORK_BYTES).then(|| bytes.to_vec());
    }
    let bytes = std::fs::read(art).ok()?;
    (bytes.len() <= MAX_ARTWORK_BYTES).then_some(bytes)
}

fn worker(app: AppHandle, rx: Receiver<Cmd>, tx: Sender<Cmd>) {
    let mut current: Option<NowPlaying> = None;
    let mut published_at = Instant::now();
    loop {
        let cmd = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let changed = match cmd {
            Cmd::Metadata {
                title,
                artist,
                album,
                duration,
                art,
            } => {
                let art_key = art.clone().unwrap_or_default();
                // Se conserva la carátula si es la misma (pistas de un mismo álbum).
                let artwork = current
                    .as_ref()
                    .filter(|now| now.art_key == art_key)
                    .and_then(|now| now.artwork.clone());
                if artwork.is_none() {
                    if let Some(art) = art.filter(|art| !art.is_empty()) {
                        let tx = tx.clone();
                        let key = art_key.clone();
                        // La carátula se carga aparte para no retrasar el título.
                        let _ = std::thread::Builder::new()
                            .name("davusic-artwork".into())
                            .spawn(move || {
                                let bytes = load_artwork(&art).map(Arc::new);
                                let _ = tx.send(Cmd::Artwork { key, bytes });
                            });
                    }
                }
                current = Some(NowPlaying {
                    title,
                    artist,
                    album,
                    duration,
                    position: 0.0,
                    playing: true,
                    art_key,
                    artwork,
                });
                true
            }
            Cmd::Artwork { key, bytes } => match current.as_mut() {
                Some(now) if now.art_key == key && bytes.is_some() => {
                    now.artwork = bytes;
                    true
                }
                _ => false,
            },
            Cmd::Status(playing) => match current.as_mut() {
                Some(now) if now.playing != playing => {
                    now.playing = playing;
                    true
                }
                _ => false,
            },
            Cmd::Sync { playing, position } => match current.as_mut() {
                Some(now) => {
                    now.position = position;
                    // iOS avanza el tiempo solo a partir de la velocidad: basta con
                    // corregirlo al cambiar de estado y de vez en cuando.
                    let changed = now.playing != playing;
                    now.playing = playing;
                    changed || published_at.elapsed() >= Duration::from_secs(20)
                }
                None => false,
            },
            Cmd::Seeked(position) => match current.as_mut() {
                Some(now) => {
                    now.position = position;
                    true
                }
                None => false,
            },
            Cmd::Clear => {
                let had = current.is_some();
                current = None;
                had
            }
        };
        if changed {
            published_at = Instant::now();
            let snapshot = current.clone();
            let _ = app.run_on_main_thread(move || publish(snapshot));
        }
    }
}

/// Carátula para la pantalla de bloqueo a partir de los bytes de la imagen.
fn artwork_from(bytes: &[u8]) -> Option<Retained<MPMediaItemArtwork>> {
    let data = NSData::with_bytes(bytes);
    // SAFETY: UIImage es de UIKit (enlazado por Tauri) y se usa en el hilo principal.
    let image: Option<Retained<AnyObject>> =
        unsafe { msg_send![class!(UIImage), imageWithData: &*data] };
    let image = image?;
    // SAFETY: `size` es una propiedad CGSize de UIImage.
    let size: CGSize = unsafe { msg_send![&*image, size] };
    let handler_image = image.clone();
    let handler =
        RcBlock::new(move |_size: CGSize| -> NonNull<AnyObject> { NonNull::from(&*handler_image) });
    // SAFETY: inicializador documentado de MPMediaItemArtwork en iOS 10+; el bloque
    // devuelve una UIImage que vive tanto como el propio bloque.
    unsafe {
        msg_send![
            MPMediaItemArtwork::alloc(),
            initWithBoundsSize: size,
            requestHandler: &*handler
        ]
    }
}

fn publish(now: Option<NowPlaying>) {
    // SAFETY: singleton de MediaPlayer usado en el hilo principal.
    let center = unsafe { MPNowPlayingInfoCenter::defaultCenter() };
    let Some(now) = now else {
        // SAFETY: como arriba.
        unsafe { center.setNowPlayingInfo(None) };
        return;
    };
    let info = NSMutableDictionary::<NSString, AnyObject>::new();
    let title = NSString::from_str(&now.title);
    let artist = NSString::from_str(&now.artist);
    let album = NSString::from_str(&now.album);
    let duration = NSNumber::new_f64(now.duration.max(0.0));
    let elapsed = NSNumber::new_f64(now.position.max(0.0));
    let rate = NSNumber::new_f64(if now.playing { 1.0 } else { 0.0 });
    let artwork = now.artwork.as_deref().and_then(|bytes| artwork_from(bytes));
    // SAFETY: claves constantes de MediaPlayer con valores del tipo documentado.
    unsafe {
        info.insert(MPMediaItemPropertyTitle, &title);
        info.insert(MPMediaItemPropertyArtist, &artist);
        info.insert(MPMediaItemPropertyAlbumTitle, &album);
        if now.duration > 0.0 {
            info.insert(MPMediaItemPropertyPlaybackDuration, &duration);
        }
        info.insert(MPNowPlayingInfoPropertyElapsedPlaybackTime, &elapsed);
        info.insert(MPNowPlayingInfoPropertyPlaybackRate, &rate);
        if let Some(artwork) = &artwork {
            info.insert(MPMediaItemPropertyArtwork, artwork);
        }
        let info: &NSDictionary<NSString, AnyObject> = &info;
        center.setNowPlayingInfo(Some(info));
    }
}
