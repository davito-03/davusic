// Controles multimedia de Linux: servidor MPRIS en un hilo local (Rc/LocalServer
// no son Send). Windows usa `smtc.rs`, iOS `now_playing.rs` y el resto `media_stub.rs`.
use std::future;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::rc::Rc;

use async_std::channel::{unbounded, Receiver, Sender};
use mpris_server::{LoopStatus, Metadata, PlaybackStatus, Player, Time, TrackId};
use tauri::{AppHandle, Emitter, Manager};

use crate::audio::AudioHandle;

#[derive(Clone)]
pub struct MediaControls {
    tx: Sender<MprisCmd>,
    enabled: bool,
}

enum MprisCmd {
    Metadata {
        track_id: String,
        title: String,
        artist: String,
        album: String,
        duration: f64,
        art_url: Option<String>,
    },
    Status(bool),
    /// Posición y estado leídos del motor en cada sondeo de la interfaz: sin esto
    /// los widgets MPRIS (barra, playerctl…) muestran una posición congelada.
    Sync {
        playing: bool,
        position: f64,
    },
    /// Salto de posición pedido por el usuario: además de guardarla se emite
    /// `Seeked`, como exige la especificación.
    Seeked(f64),
    Modes {
        repeat: String,
        shuffle: bool,
    },
    Volume(f64),
    Clear,
}

impl MediaControls {
    pub fn spawn(app: AppHandle, audio: AudioHandle) -> Self {
        let (tx, rx) = unbounded();
        let thread_tx = tx.clone();
        let enabled = std::thread::Builder::new()
            .name("davusic-mpris".into())
            .spawn(move || {
                async_std::task::block_on(async move {
                    let player = match Player::builder("io.github.davo.davusic")
                        .identity("Davusic")
                        .desktop_entry("davusic")
                        .can_raise(true)
                        .supported_uri_schemes(["file"])
                        .supported_mime_types([
                            "audio/mpeg",
                            "audio/flac",
                            "audio/ogg",
                            "audio/opus",
                            "audio/mp4",
                            "audio/x-m4a",
                            "audio/aac",
                            "audio/wav",
                            "audio/x-wav",
                            "audio/x-aiff",
                            "audio/x-wavpack",
                            "audio/x-ape",
                        ])
                        .can_play(true)
                        .can_pause(true)
                        .can_go_next(true)
                        .can_go_previous(true)
                        .can_seek(true)
                        .can_control(true)
                        .build()
                        .await
                    {
                        Ok(player) => player,
                        Err(_) => return,
                    };

                    {
                        // Pulsar el reproductor en la barra del escritorio trae Davusic al frente.
                        let app = app.clone();
                        player.connect_raise(move |_| {
                            if let Some(window) = app.get_webview_window("main") {
                                let _ = window.unminimize();
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        });
                    }
                    {
                        // `playerctl open file:///…` suena como «Abrir con Davusic».
                        let app = app.clone();
                        player.connect_open_uri(move |_, uri: &str| {
                            let opened = crate::paths_from_args([uri.to_string()], Path::new("/"));
                            if !opened.is_empty() {
                                let _ = app.emit("open-paths", opened);
                            }
                        });
                    }
                    {
                        let app = app.clone();
                        player.connect_play(move |_| emit_action(&app, "play"));
                    }
                    {
                        let app = app.clone();
                        player.connect_pause(move |_| emit_action(&app, "pause"));
                    }
                    {
                        let app = app.clone();
                        player.connect_play_pause(move |_| emit_action(&app, "playpause"));
                    }
                    {
                        let app = app.clone();
                        player.connect_next(move |_| emit_action(&app, "next"));
                    }
                    {
                        let app = app.clone();
                        player.connect_previous(move |_| emit_action(&app, "previous"));
                    }
                    {
                        let app = app.clone();
                        player.connect_stop(move |_| emit_action(&app, "stop"));
                    }
                    {
                        // Seek(offset): salto relativo (playerctl position 10+, teclas multimedia…).
                        let app = app.clone();
                        player.connect_seek(move |_: &Player, offset: Time| {
                            let seconds = offset.as_micros() as f64 / 1_000_000.0;
                            let _ = app.emit(
                                "mpris-action",
                                serde_json::json!({ "action": "seek-relative", "offset": seconds }),
                            );
                        });
                    }
                    {
                        let app = app.clone();
                        player.connect_set_position(
                            move |_: &Player, _track: &mpris_server::TrackId, position: Time| {
                                let seconds = position.as_micros() as f64 / 1_000_000.0;
                                let _ = app.emit(
                                    "mpris-action",
                                    serde_json::json!({ "action": "seek", "position": seconds }),
                                );
                            },
                        );
                    }
                    {
                        let audio = audio.clone();
                        let app = app.clone();
                        player.connect_set_volume(move |_: &Player, volume: f64| {
                            let _ = audio.volume(volume.clamp(0.0, 1.0) as f32);
                            let _ = app.emit(
                                "mpris-volume",
                                serde_json::json!({ "volume": volume.clamp(0.0, 1.0) }),
                            );
                        });
                    }
                    {
                        let app = app.clone();
                        player.connect_set_loop_status(move |_: &Player, status: LoopStatus| {
                            let action = match status {
                                LoopStatus::None => "loop-off",
                                LoopStatus::Track => "loop-one",
                                LoopStatus::Playlist => "loop-all",
                            };
                            emit_action(&app, action);
                        });
                    }
                    {
                        let app = app.clone();
                        player.connect_set_shuffle(move |_: &Player, shuffle: bool| {
                            emit_action(&app, if shuffle { "shuffle-on" } else { "shuffle-off" });
                        });
                    }

                    let shared: Rc<Player> = Rc::new(player);
                    let command_player = shared.clone();
                    async_std::task::spawn_local(async move {
                        command_loop(rx, command_player).await;
                    });
                    async_std::task::spawn_local(shared.run());
                    future::pending::<()>().await;
                });
            })
            .is_ok();
        if !enabled {
            let _ = thread_tx.try_send(MprisCmd::Clear);
        }
        Self { tx, enabled }
    }

    pub fn update_track(
        &self,
        id: &str,
        title: &str,
        artist: &str,
        album: &str,
        duration: f64,
        art_url: Option<String>,
    ) {
        self.send(MprisCmd::Metadata {
            track_id: id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            duration,
            art_url,
        });
    }

    pub fn set_playing(&self, playing: bool) {
        self.send(MprisCmd::Status(playing));
    }

    /// Refleja el estado real del motor (posición y reproducción/pausa).
    pub fn sync(&self, playing: bool, seconds: f64) {
        self.send(MprisCmd::Sync {
            playing,
            position: seconds,
        });
    }

    /// Salto de posición: actualiza la posición y emite la señal `Seeked`.
    pub fn seeked(&self, seconds: f64) {
        self.send(MprisCmd::Seeked(seconds));
    }

    /// Repetición (`off`, `all`, `one`) y aleatorio, para que el escritorio los muestre.
    pub fn set_modes(&self, repeat: &str, shuffle: bool) {
        self.send(MprisCmd::Modes {
            repeat: repeat.to_string(),
            shuffle,
        });
    }

    pub fn set_volume(&self, value: f64) {
        self.send(MprisCmd::Volume(value));
    }

    pub fn clear(&self) {
        self.send(MprisCmd::Clear);
    }

    fn send(&self, cmd: MprisCmd) {
        if self.enabled {
            let _ = self.tx.try_send(cmd);
        }
    }
}

async fn command_loop(rx: Receiver<MprisCmd>, player: Rc<Player>) {
    while let Ok(cmd) = rx.recv().await {
        match cmd {
            MprisCmd::Metadata {
                track_id,
                title,
                artist,
                album,
                duration,
                art_url,
            } => {
                let path = track_path(&track_id);
                let mut metadata = Metadata::builder().trackid(path).title(title).album(album);
                if !artist.trim().is_empty() {
                    metadata = metadata.artist([artist]);
                }
                if duration > 0.0 {
                    metadata = metadata.length(Time::from_millis((duration * 1000.0) as i64));
                }
                if let Some(art_url) = art_url {
                    // Las carátulas de la caché llegan como ruta; MPRIS pide una URL.
                    let art_url = if art_url.starts_with('/') {
                        format!("file://{art_url}")
                    } else {
                        art_url
                    };
                    metadata = metadata.art_url(art_url);
                }
                player.set_position(Time::ZERO);
                let _ = player.set_metadata(metadata.build()).await;
                let _ = player.set_playback_status(PlaybackStatus::Playing).await;
            }
            MprisCmd::Status(playing) => {
                let _ = player
                    .set_playback_status(if playing {
                        PlaybackStatus::Playing
                    } else {
                        PlaybackStatus::Paused
                    })
                    .await;
            }
            MprisCmd::Sync { playing, position } => {
                player.set_position(time_from_secs(position));
                let _ = player
                    .set_playback_status(if playing {
                        PlaybackStatus::Playing
                    } else {
                        PlaybackStatus::Paused
                    })
                    .await;
            }
            MprisCmd::Seeked(seconds) => {
                let position = time_from_secs(seconds);
                player.set_position(position);
                let _ = player.seeked(position).await;
            }
            MprisCmd::Modes { repeat, shuffle } => {
                let status = match repeat.as_str() {
                    "one" => LoopStatus::Track,
                    "all" => LoopStatus::Playlist,
                    _ => LoopStatus::None,
                };
                let _ = player.set_loop_status(status).await;
                let _ = player.set_shuffle(shuffle).await;
            }
            MprisCmd::Volume(value) => {
                let _ = player.set_volume(value).await;
            }
            MprisCmd::Clear => {
                let _ = player.set_metadata(Metadata::new()).await;
                let _ = player.set_playback_status(PlaybackStatus::Stopped).await;
            }
        }
    }
}

fn time_from_secs(seconds: f64) -> Time {
    let seconds = if seconds.is_finite() {
        seconds.max(0.0)
    } else {
        0.0
    };
    Time::from_millis((seconds * 1000.0) as i64)
}

fn track_path(id: &str) -> TrackId {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    let path = format!("/io/github/davo/davusic/track/{:016x}", hasher.finish());
    TrackId::try_from(path).unwrap_or(TrackId::NO_TRACK)
}

fn emit_action(app: &AppHandle, action: &str) {
    let _ = app.emit("mpris-action", serde_json::json!({ "action": action }));
}
