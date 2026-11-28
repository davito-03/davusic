// Davusic — native, local-first music player.

mod audio;
mod dialogs;
mod library;
mod lyrics;
mod models;
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(not(target_os = "linux"))]
#[path = "mpris_stub.rs"]
mod mpris;
mod net;
mod palette;
mod paths;
mod platform;
mod playlist_import;
mod spotify;
mod theme;
mod youtube;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use audio::AudioHandle;
use models::{
    AudioDeviceInfo, AudioSettings, Config, DownloadRequest, DownloadResult, DownloadedFile,
    ImportBundle, ImportMatch, ImportedTrack, LibraryScanResult, LibrarySnapshot, LyricsResult,
    OnlineTrack, PlaybackRequest, PlayerSnapshot, SpotifyPlaylistPage, SpotifyStatus, UserCatalog,
    WallpaperDiscovery, YoutubeToolsStatus,
};
use mpris::MprisHandle;
use paths::Paths;
use playlist_import::ExportPlaylist;

fn audio_settings_from_config(config: &Config) -> AudioSettings {
    AudioSettings {
        replay_gain: config.replay_gain.clone(),
        crossfade_secs: config.crossfade_secs,
        eq_enabled: config.eq_enabled,
        eq_bands: config.eq_bands,
        audio_device: config.audio_device.clone(),
        youtube_codec: config.youtube_codec.clone(),
    }
}

fn sanitize_audio_settings(mut settings: AudioSettings) -> AudioSettings {
    settings.replay_gain = match settings.replay_gain.trim().to_ascii_lowercase().as_str() {
        "track" => "track".to_string(),
        "album" => "album".to_string(),
        _ => "off".to_string(),
    };
    settings.crossfade_secs = if settings.crossfade_secs.is_finite() {
        settings.crossfade_secs.clamp(0.0, 8.0)
    } else {
        0.0
    };
    for band in &mut settings.eq_bands {
        *band = if band.is_finite() {
            band.clamp(-12.0, 12.0)
        } else {
            0.0
        };
    }
    settings.audio_device = settings
        .audio_device
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    settings.youtube_codec = match settings.youtube_codec.trim().to_ascii_lowercase().as_str() {
        "opus" => "opus".to_string(),
        "m4a" | "aac" => "m4a".to_string(),
        _ => "auto".to_string(),
    };
    settings
}

struct AppState {
    paths: Arc<Paths>,
    config: Mutex<Config>,
    library: Mutex<LibrarySnapshot>,
    audio: AudioHandle,
    mpris: MprisHandle,
    spotify_cancel: Arc<AtomicBool>,
    play_generation: AtomicU64,
    data_epoch: AtomicU64,
}

fn read_config(paths: &Paths) -> Config {
    std::fs::read_to_string(&paths.config_file)
        .ok()
        .and_then(|raw| serde_json::from_str::<Config>(&raw).ok())
        .unwrap_or_default()
}

fn write_config(paths: &Paths, config: &Config) {
    if let Ok(raw) = serde_json::to_string_pretty(config) {
        let _ = std::fs::create_dir_all(&paths.config_dir);
        let _ = std::fs::write(&paths.config_file, raw);
    }
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct FactoryResetReport {
    removed: Vec<String>,
    warnings: Vec<String>,
    kept: Vec<String>,
}

fn remove_for_reset(path: &Path, report: &mut FactoryResetReport) {
    if !path.exists() {
        return;
    }
    let result = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match result {
        Ok(()) => report.removed.push(path.display().to_string()),
        Err(error) => report
            .warnings
            .push(format!("No se pudo borrar {}: {error}", path.display())),
    }
}

fn reset_storage(paths: &Paths) -> FactoryResetReport {
    let mut report = FactoryResetReport::default();

    // La configuración, la caché y sus copias antiguas se eliminan completas.
    remove_for_reset(&paths.config_dir, &mut report);
    remove_for_reset(&paths.cache_dir, &mut report);
    for legacy in paths.legacy_dirs() {
        remove_for_reset(&legacy, &mut report);
    }

    // ~/.local/share/davusic contiene la caché persistente y bin/yt-dlp. Solo
    // borramos los datos de Davusic; las herramientas instaladas se conservan.
    if let Ok(entries) = std::fs::read_dir(&paths.data_dir) {
        for entry in entries.flatten() {
            if entry.file_name() == "bin" {
                continue;
            }
            remove_for_reset(&entry.path(), &mut report);
        }
    }

    paths.ensure_layout();
    if paths.tools.is_dir() {
        report
            .kept
            .push("yt-dlp y las herramientas locales de bin/".into());
    }
    report
}

fn add_unique_folder(config: &mut Config, path: &Path) -> bool {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !canonical.is_dir() {
        return false;
    }
    let value = canonical.to_string_lossy().to_string();
    if config.folders.iter().any(|folder| {
        let existing = PathBuf::from(folder);
        std::fs::canonicalize(&existing).unwrap_or(existing) == canonical
    }) {
        return true;
    }
    config.folders.push(value);
    true
}

fn save_scan(
    app: &AppHandle,
    state: &AppState,
    snapshot: LibrarySnapshot,
    previous: usize,
) -> LibraryScanResult {
    library::save_cache(&state.paths, &snapshot);
    *state.library.lock() = snapshot.clone();
    let _ = app.emit("library-updated", snapshot.clone());
    LibraryScanResult {
        added_tracks: snapshot.tracks.len().saturating_sub(previous),
        library: snapshot,
    }
}

async fn scan_in_background(
    app: AppHandle,
    paths: Arc<Paths>,
    config: Config,
    previous: usize,
    force: bool,
) -> Result<LibraryScanResult, String> {
    let epoch = app.state::<AppState>().data_epoch.load(Ordering::SeqCst);
    let handle = app.clone();
    let snapshot = tauri::async_runtime::spawn_blocking(move || {
        library::scan(&paths, &config, Some(&handle), force)
    })
    .await
    .map_err(|error| format!("El escaneo se interrumpió: {error}"))?;
    let state = app.state::<AppState>();
    if state.data_epoch.load(Ordering::SeqCst) != epoch {
        return Err("El restablecimiento de fábrica canceló el escaneo.".into());
    }
    Ok(save_scan(&app, &state, snapshot, previous))
}

// ---------- biblioteca ----------

#[tauri::command]
fn get_local_library(state: tauri::State<'_, AppState>) -> LibrarySnapshot {
    state.library.lock().clone()
}

#[tauri::command]
async fn rescan_library(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<LibraryScanResult, String> {
    let config = state.config.lock().clone();
    let previous = state.library.lock().tracks.len();
    // Un reescaneo pedido a mano relee todas las etiquetas y carátulas.
    scan_in_background(app, state.paths.clone(), config, previous, true).await
}

#[tauri::command]
async fn add_music_folder(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<Option<LibraryScanResult>, String> {
    let Some(folder) = dialogs::pick_folder("Añadir música a Davusic") else {
        return Ok(None);
    };
    add_and_scan_folder(app, state, folder.to_string_lossy().to_string())
        .await
        .map(Some)
}

#[tauri::command]
async fn add_folder_path(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    path: String,
) -> Result<LibraryScanResult, String> {
    add_and_scan_folder(app, state, path).await
}

async fn add_and_scan_folder(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    raw: String,
) -> Result<LibraryScanResult, String> {
    let path = PathBuf::from(&raw);
    if !path.is_dir() {
        return Err(format!("La carpeta no existe o no es accesible: {raw}"));
    }
    let mut config = state.config.lock().clone();
    if !add_unique_folder(&mut config, &path) {
        return Err("No se pudo añadir esa carpeta.".into());
    }
    write_config(&state.paths, &config);
    *state.config.lock() = config.clone();
    let previous = state.library.lock().tracks.len();
    scan_in_background(app, state.paths.clone(), config, previous, false).await
}

#[tauri::command]
async fn remove_music_folder(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    path: String,
) -> Result<LibraryScanResult, String> {
    let mut config = state.config.lock().clone();
    let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| PathBuf::from(&path));
    config.folders.retain(|folder| {
        let existing = PathBuf::from(folder);
        let resolved = std::fs::canonicalize(&existing).unwrap_or(existing);
        resolved != canonical && *folder != path
    });
    write_config(&state.paths, &config);
    *state.config.lock() = config.clone();
    let previous = state.library.lock().tracks.len();
    scan_in_background(app, state.paths.clone(), config, previous, false).await
}

#[tauri::command]
fn show_in_folder(path: String) -> Result<(), String> {
    let target = PathBuf::from(&path);
    let folder = if target.is_dir() {
        target
    } else {
        target
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "No se encontró la ubicación del archivo.".to_string())?
    };
    platform::reveal_in_folder(&folder)
}

// ---------- reproducción ----------

#[tauri::command]
async fn play_track(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    request: PlaybackRequest,
) -> Result<serde_json::Value, String> {
    let gen = state.play_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let mut request = request;
    if request.path.trim().is_empty() && !request.uri.trim().is_empty() {
        request.path = request.uri.clone();
    }
    let mut resolved_uri = request.uri.clone();
    let mut resolved_cover = request.cover.clone();
    let mut resolved_video_id = String::new();

    if youtube::needs_prepare(&request) {
        let _ = app.emit(
            "playback-status",
            serde_json::json!({
                "stage": "resolve",
                "message": "Conectando con la canción…",
                "track_id": request.id,
            }),
        );
        let paths = state.paths.clone();
        let hint = if request.path.trim().is_empty() {
            request.uri.clone()
        } else {
            request.path.clone()
        };
        let title = request.title.clone();
        let artist = request.artist.clone();
        let wanted_duration = request.duration;
        let codec = state.config.lock().youtube_codec.clone();
        let prepared = tauri::async_runtime::spawn_blocking(move || {
            youtube::prepare_playback_with_codec(
                &paths,
                &hint,
                &title,
                &artist,
                wanted_duration,
                &codec,
            )
        })
        .await
        .map_err(|error| format!("La preparación se interrumpió: {error}"))??;
        if state.play_generation.load(Ordering::SeqCst) != gen {
            return Ok(serde_json::json!({ "cancelled": true, "playing": false }));
        }
        request.path = prepared.path.to_string_lossy().to_string();
        if prepared.duration > 0.0 {
            request.duration = prepared.duration;
        }
        if request.cover.is_empty() && !prepared.cover.is_empty() {
            request.cover = prepared.cover.clone();
        }
        resolved_uri = prepared.url;
        resolved_cover = request.cover.clone();
        resolved_video_id = prepared.video_id;
        let _ = app.emit(
            "playback-status",
            serde_json::json!({
                "stage": "play",
                "message": "Reproduciendo",
                "track_id": request.id,
            }),
        );
    }

    let duration = state.audio.play(request.clone())?;
    let art_url = state
        .paths
        .cover_file_from_url(&request.cover)
        .map(|path| format!("file://{}", path.display()))
        .or_else(|| {
            if request.cover.starts_with("https://") || request.cover.starts_with("http://") {
                Some(request.cover.clone())
            } else {
                None
            }
        });
    state.mpris.update_track(
        &request.id,
        &request.title,
        &request.artist,
        &request.album,
        duration,
        art_url,
    );
    state.mpris.set_playing(true);
    state.mpris.set_position(0.0);
    let snapshot = state.audio.snapshot();
    state.mpris.set_volume(snapshot.volume.min(1.0));
    Ok(serde_json::json!({
        "duration": duration,
        "playing": true,
        "uri": resolved_uri,
        "cover": resolved_cover,
        "video_id": resolved_video_id,
    }))
}

/// Deja lista la siguiente canción de la cola (búsqueda y audio en caché)
/// mientras suena la actual, para que el cambio de pista sea inmediato.
#[tauri::command]
async fn prefetch_track(
    state: tauri::State<'_, AppState>,
    request: PlaybackRequest,
) -> Result<serde_json::Value, String> {
    let mut request = request;
    if request.path.trim().is_empty() && !request.uri.trim().is_empty() {
        request.path = request.uri.clone();
    }
    if !youtube::needs_prepare(&request) {
        return Ok(serde_json::json!({ "ready": true }));
    }
    let epoch = state.data_epoch.load(Ordering::SeqCst);
    let paths = state.paths.clone();
    let codec = state.config.lock().youtube_codec.clone();
    let prepared = tauri::async_runtime::spawn_blocking(move || {
        youtube::prepare_playback_with_codec(
            &paths,
            &request.path,
            &request.title,
            &request.artist,
            request.duration,
            &codec,
        )
    })
    .await
    .map_err(|error| format!("La precarga se interrumpió: {error}"))??;
    if state.data_epoch.load(Ordering::SeqCst) != epoch {
        return Err("El restablecimiento de fábrica canceló la precarga.".into());
    }
    Ok(serde_json::json!({
        "ready": true,
        "uri": prepared.url,
        "video_id": prepared.video_id,
        "cover": prepared.cover,
    }))
}

/// Prepara y encola la siguiente pista dentro del motor nativo para reproducción
/// gapless o transición suave sin pausa al terminar la canción actual.
#[tauri::command]
async fn queue_next_track(
    state: tauri::State<'_, AppState>,
    request: PlaybackRequest,
) -> Result<serde_json::Value, String> {
    let gen = state.play_generation.load(Ordering::SeqCst);
    let mut request = request;
    if request.path.trim().is_empty() && !request.uri.trim().is_empty() {
        request.path = request.uri.clone();
    }
    let mut resolved_uri = request.uri.clone();
    let mut resolved_cover = request.cover.clone();
    let mut resolved_video_id = String::new();

    if youtube::needs_prepare(&request) {
        let paths = state.paths.clone();
        let hint = if request.path.trim().is_empty() {
            request.uri.clone()
        } else {
            request.path.clone()
        };
        let title = request.title.clone();
        let artist = request.artist.clone();
        let wanted_duration = request.duration;
        let codec = state.config.lock().youtube_codec.clone();
        let prepared = tauri::async_runtime::spawn_blocking(move || {
            youtube::prepare_playback_with_codec(
                &paths,
                &hint,
                &title,
                &artist,
                wanted_duration,
                &codec,
            )
        })
        .await
        .map_err(|error| format!("La preparación se interrumpió: {error}"))??;
        if state.play_generation.load(Ordering::SeqCst) != gen {
            return Ok(serde_json::json!({ "queued": false, "cancelled": true }));
        }
        request.path = prepared.path.to_string_lossy().to_string();
        if prepared.duration > 0.0 {
            request.duration = prepared.duration;
        }
        if request.cover.is_empty() && !prepared.cover.is_empty() {
            request.cover = prepared.cover.clone();
        }
        resolved_uri = prepared.url;
        resolved_cover = request.cover.clone();
        resolved_video_id = prepared.video_id;
    }

    state.audio.queue_next(request.clone())?;
    Ok(serde_json::json!({
        "queued": true,
        "track_id": request.id,
        "uri": resolved_uri,
        "cover": resolved_cover,
        "video_id": resolved_video_id,
    }))
}

#[tauri::command]
fn clear_next_track(state: tauri::State<'_, AppState>) {
    state.audio.clear_queued();
}

#[tauri::command]
fn get_audio_settings(state: tauri::State<'_, AppState>) -> AudioSettings {
    audio_settings_from_config(&state.config.lock())
}

#[tauri::command]
async fn set_audio_settings(
    state: tauri::State<'_, AppState>,
    settings: AudioSettings,
) -> Result<serde_json::Value, String> {
    let clean = sanitize_audio_settings(settings);
    let applied = {
        let audio = state.audio.clone();
        let next = clean.clone();
        tauri::async_runtime::spawn_blocking(move || audio.apply_settings(next))
            .await
            .map_err(|error| format!("No se pudo aplicar el ajuste de audio: {error}"))?
    }?;
    {
        let mut config = state.config.lock();
        config.replay_gain = clean.replay_gain.clone();
        config.crossfade_secs = clean.crossfade_secs;
        config.eq_enabled = clean.eq_enabled;
        config.eq_bands = clean.eq_bands;
        config.audio_device = clean.audio_device.clone();
        config.youtube_codec = clean.youtube_codec.clone();
        write_config(&state.paths, &config);
    }
    Ok(serde_json::json!({
        "settings": clean,
        "active_device": applied,
    }))
}

#[tauri::command]
async fn list_audio_devices() -> Vec<AudioDeviceInfo> {
    tauri::async_runtime::spawn_blocking(audio::list_output_devices)
        .await
        .unwrap_or_default()
}

#[tauri::command]
async fn search_online(
    state: tauri::State<'_, AppState>,
    query: String,
) -> Result<Vec<OnlineTrack>, String> {
    let paths = state.paths.clone();
    tauri::async_runtime::spawn_blocking(move || youtube::search_catalog(&paths, &query))
        .await
        .map_err(|error| format!("La búsqueda se interrumpió: {error}"))?
}

#[tauri::command]
fn pause_playback(state: tauri::State<'_, AppState>) -> Result<serde_json::Value, String> {
    state.audio.pause()?;
    state.mpris.set_playing(false);
    Ok(serde_json::json!({ "playing": false }))
}

#[tauri::command]
fn resume_playback(state: tauri::State<'_, AppState>) -> Result<serde_json::Value, String> {
    state.audio.resume()?;
    state.mpris.set_playing(true);
    Ok(serde_json::json!({ "playing": true }))
}

#[tauri::command]
fn stop_playback(state: tauri::State<'_, AppState>) -> Result<(), String> {
    state.audio.stop()?;
    state.mpris.clear();
    Ok(())
}

#[tauri::command]
fn seek_playback(state: tauri::State<'_, AppState>, position: f64) -> Result<(), String> {
    state.audio.seek(position)?;
    state.mpris.set_position(position);
    Ok(())
}

#[tauri::command]
fn set_playback_volume(
    state: tauri::State<'_, AppState>,
    volume: f64,
) -> Result<serde_json::Value, String> {
    let value = volume.clamp(0.0, 1.0);
    state.audio.volume(value as f32)?;
    state.mpris.set_volume(value);
    Ok(serde_json::json!({ "volume": value }))
}

#[tauri::command]
fn get_player_state(state: tauri::State<'_, AppState>) -> PlayerSnapshot {
    state.audio.snapshot()
}

// ---------- temas de wallpapers ----------

#[tauri::command]
async fn discover_wallpapers(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    force: Option<bool>,
    folder: Option<String>,
) -> Result<WallpaperDiscovery, String> {
    let mut config = state.config.lock().clone();
    if let Some(folder) = folder {
        let path = PathBuf::from(&folder);
        if !path.is_dir() {
            return Err(format!("La carpeta de wallpapers no existe: {folder}"));
        }
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        config.wallpaper_dir = Some(canonical.to_string_lossy().to_string());
        write_config(&state.paths, &config);
        *state.config.lock() = config.clone();
    }
    let paths = state.paths.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        theme::discover(&paths, &config, None, force.unwrap_or(false), Some(&handle))
    })
    .await
    .map_err(|error| format!("El análisis de wallpapers se interrumpió: {error}"))
}

#[tauri::command]
async fn choose_wallpaper_folder(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<Option<WallpaperDiscovery>, String> {
    let Some(folder) = dialogs::pick_folder("Elegir carpeta de wallpapers") else {
        return Ok(None);
    };
    let path = std::fs::canonicalize(&folder).unwrap_or(folder);
    let mut config = state.config.lock().clone();
    config.wallpaper_dir = Some(path.to_string_lossy().to_string());
    write_config(&state.paths, &config);
    *state.config.lock() = config.clone();
    let paths = state.paths.clone();
    let handle = app.clone();
    let discovery = tauri::async_runtime::spawn_blocking(move || {
        theme::discover(&paths, &config, None, false, Some(&handle))
    })
    .await
    .map_err(|error| format!("El análisis de wallpapers se interrumpió: {error}"))?;
    Ok(Some(discovery))
}

// ---------- importación de playlists ----------

#[tauri::command]
fn import_playlist_file() -> Result<Option<ImportBundle>, String> {
    let filters: &[dialogs::Filter] = &[
        (
            "Playlists (ZIP, CSV, JSON, M3U)",
            &["zip", "csv", "json", "m3u", "m3u8", "txt", "tsv"],
        ),
        ("Todos los archivos", &["*"]),
    ];
    let Some(path) = dialogs::pick_file("Importar playlist", filters) else {
        return Ok(None);
    };
    playlist_import::parse_file(&path).map(Some)
}

#[tauri::command]
fn import_exportify_file() -> Result<Option<ImportBundle>, String> {
    let filters: &[dialogs::Filter] = &[
        ("Exportify (ZIP o CSV)", &["zip", "csv"]),
        ("Todos los archivos", &["*"]),
    ];
    let Some(path) = dialogs::pick_file("Importar desde Exportify", filters) else {
        return Ok(None);
    };
    playlist_import::parse_file(&path).map(Some)
}

#[tauri::command]
fn export_exportify_zip(playlists: Vec<ExportPlaylist>) -> Result<Option<String>, String> {
    let filters: &[dialogs::Filter] = &[("Archivo ZIP", &["zip"])];
    let Some(mut path) = dialogs::save_file(
        "Exportar playlists para Exportify",
        "davusic-exportify.zip",
        filters,
    ) else {
        return Ok(None);
    };
    if path.extension().is_none() {
        path.set_extension("zip");
    }
    playlist_import::save_exportify_zip(&path, &playlists)?;
    Ok(Some(path.to_string_lossy().to_string()))
}

#[tauri::command]
fn export_exportify_csv(playlist: ExportPlaylist) -> Result<Option<String>, String> {
    let suggested = format!(
        "{}.csv",
        playlist
            .name
            .trim()
            .chars()
            .take(70)
            .collect::<String>()
            .replace(['/', '\\', ':'], "-")
    );
    let filters: &[dialogs::Filter] = &[("Archivo CSV", &["csv"])];
    let Some(mut path) =
        dialogs::save_file("Exportar playlist para Exportify", &suggested, filters)
    else {
        return Ok(None);
    };
    if path.extension().is_none() {
        path.set_extension("csv");
    }
    playlist_import::save_exportify_csv(&path, &playlist)?;
    Ok(Some(path.to_string_lossy().to_string()))
}

#[tauri::command]
fn parse_playlist_path(path: String) -> Result<ImportBundle, String> {
    playlist_import::parse_file(Path::new(&path))
}

/// Importa de una vez varios archivos (por ejemplo, los CSV sueltos de Exportify).
#[tauri::command]
async fn parse_playlist_paths(paths: Vec<String>) -> Result<ImportBundle, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        playlist_import::parse_files(&paths)
    })
    .await
    .map_err(|error| format!("La importación se interrumpió: {error}"))?
}

/// Importa una playlist recibida en memoria desde el selector web/SAF (Android).
#[tauri::command]
async fn parse_playlist_bytes(
    state: tauri::State<'_, AppState>,
    filename: String,
    bytes: Vec<u8>,
) -> Result<ImportBundle, String> {
    if bytes.len() > 32 * 1024 * 1024 {
        return Err("El archivo es demasiado grande para importarlo de una sola vez.".into());
    }
    let ext = Path::new(&filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("csv")
        .to_ascii_lowercase();
    let safe_ext = match ext.as_str() {
        "zip" | "csv" | "tsv" | "json" | "m3u" | "m3u8" | "txt" => ext.as_str(),
        _ => "csv",
    };
    let stem: String = Path::new(&filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("playlist")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let clean_stem = if stem.trim().is_empty() {
        "playlist".to_string()
    } else {
        stem.trim().to_string()
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_dir = state.paths.cache_dir.join(format!("import-tmp-{stamp}"));
    let temp_path = temp_dir.join(format!("{clean_stem}.{safe_ext}"));
    tauri::async_runtime::spawn_blocking(move || {
        std::fs::create_dir_all(&temp_dir)
            .map_err(|error| format!("No se pudo preparar la importación temporal: {error}"))?;
        let parsed = match std::fs::write(&temp_path, &bytes) {
            Ok(()) => playlist_import::parse_file(&temp_path),
            Err(error) => Err(format!("No se pudo leer el archivo importado: {error}")),
        };
        let _ = std::fs::remove_dir_all(&temp_dir);
        parsed
    })
    .await
    .map_err(|error| format!("La importación se interrumpió: {error}"))?
}

fn default_downloads_dir(paths: &Paths) -> PathBuf {
    if platform::IS_MOBILE {
        // En móvil los CSV/ZIP se eligen con el selector del sistema; aquí solo
        // queda el buzón interno de importación.
        return paths.exportify_inbox();
    }
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
        .unwrap_or_else(|| paths.exportify_inbox())
}

/// Lista los CSV/ZIP de Exportify que haya en la carpeta de descargas o en la elegida.
#[tauri::command]
async fn exportify_downloads(
    state: tauri::State<'_, AppState>,
    folder: Option<String>,
) -> Result<models::ExportifyDownloads, String> {
    let configured = state.config.lock().exportify_dir.clone();
    let paths = state.paths.clone();
    let inbox = paths.exportify_inbox();
    tauri::async_runtime::spawn_blocking(move || {
        let override_dir = folder
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty())
            .or_else(|| configured.filter(|f| !f.trim().is_empty()));
        let (target, is_custom) = match override_dir {
            Some(custom) => {
                let candidate = PathBuf::from(&custom);
                if candidate.is_dir() {
                    (candidate, true)
                } else {
                    (default_downloads_dir(&paths), false)
                }
            }
            None => (default_downloads_dir(&paths), false),
        };
        playlist_import::find_exportify_downloads_with_inbox(&target, Some(&inbox), is_custom)
    })
    .await
    .map_err(|error| format!("No se pudo revisar la carpeta de descargas: {error}"))
}

#[tauri::command]
async fn choose_exportify_folder(
    state: tauri::State<'_, AppState>,
) -> Result<Option<models::ExportifyDownloads>, String> {
    let Some(folder) = dialogs::pick_folder("Elegir carpeta de descargas de Exportify") else {
        return Ok(None);
    };
    let path = std::fs::canonicalize(&folder).unwrap_or(folder);
    let mut config = state.config.lock().clone();
    config.exportify_dir = Some(path.to_string_lossy().to_string());
    write_config(&state.paths, &config);
    *state.config.lock() = config;
    let inbox = state.paths.exportify_inbox();
    let found = tauri::async_runtime::spawn_blocking(move || {
        playlist_import::find_exportify_downloads_with_inbox(&path, Some(&inbox), true)
    })
    .await
    .map_err(|error| format!("No se pudo revisar la carpeta elegida: {error}"))?;
    Ok(Some(found))
}

#[tauri::command]
async fn reset_exportify_folder(
    state: tauri::State<'_, AppState>,
) -> Result<models::ExportifyDownloads, String> {
    let mut config = state.config.lock().clone();
    config.exportify_dir = None;
    write_config(&state.paths, &config);
    *state.config.lock() = config;
    let paths = state.paths.clone();
    let inbox = paths.exportify_inbox();
    tauri::async_runtime::spawn_blocking(move || {
        let folder = default_downloads_dir(&paths);
        playlist_import::find_exportify_downloads_with_inbox(&folder, Some(&inbox), false)
    })
    .await
    .map_err(|error| format!("No se pudo revisar la carpeta de descargas: {error}"))
}

#[tauri::command]
fn parse_playlist_text(text: String, name: Option<String>) -> Result<ImportBundle, String> {
    playlist_import::parse_text_pasted(&text, name.as_deref().unwrap_or("Playlist pegada"))
}

#[tauri::command]
async fn import_playlist_url(
    state: tauri::State<'_, AppState>,
    url: String,
) -> Result<ImportBundle, String> {
    let paths = state.paths.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let lower = url.to_lowercase();
        if lower.contains("spotify.com")
            || lower.contains("spotify.link")
            || lower.contains("spotify.app.link")
            || lower.starts_with("spotify:")
        {
            let resolved = playlist_import::resolve_spotify_short_url(&url);
            if spotify::is_connected(&paths) {
                if let Ok(bundle) = spotify::import_url(&paths, &resolved) {
                    return Ok(bundle);
                }
            }
            playlist_import::spotify_from_url(&resolved)
        } else if lower.contains("youtube.com") || lower.contains("youtu.be") {
            playlist_import::youtube_from_url(&paths, &url)
        } else {
            Err("Pega un enlace de Spotify, YouTube o YouTube Music.".into())
        }
    })
    .await
    .map_err(|error| format!("La importación se interrumpió: {error}"))?
}

// ---------- cuenta de Spotify ----------

#[tauri::command]
fn spotify_status(state: tauri::State<'_, AppState>) -> SpotifyStatus {
    spotify::status(&state.paths)
}

#[tauri::command]
fn spotify_save_client_id(
    state: tauri::State<'_, AppState>,
    client_id: String,
) -> Result<SpotifyStatus, String> {
    spotify::save_client_id(&state.paths, &client_id)
}

#[tauri::command]
fn spotify_logout(state: tauri::State<'_, AppState>) -> Result<SpotifyStatus, String> {
    state.spotify_cancel.store(true, Ordering::SeqCst);
    spotify::logout(&state.paths)
}

#[tauri::command]
async fn spotify_login(state: tauri::State<'_, AppState>) -> Result<SpotifyStatus, String> {
    let paths = state.paths.clone();
    let cancel = state.spotify_cancel.clone();
    tauri::async_runtime::spawn_blocking(move || spotify::login(&paths, &cancel))
        .await
        .map_err(|error| format!("El inicio de sesión de Spotify se interrumpió: {error}"))?
}

#[tauri::command]
fn spotify_login_cancel(state: tauri::State<'_, AppState>) {
    state.spotify_cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
async fn spotify_playlists(
    state: tauri::State<'_, AppState>,
    offset: Option<u32>,
) -> Result<SpotifyPlaylistPage, String> {
    let paths = state.paths.clone();
    tauri::async_runtime::spawn_blocking(move || spotify::playlists(&paths, offset.unwrap_or(0)))
        .await
        .map_err(|error| format!("La consulta de playlists se interrumpió: {error}"))?
}

#[tauri::command]
async fn spotify_import_playlist(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    playlist_id: String,
) -> Result<ImportBundle, String> {
    let paths = state.paths.clone();
    let handle = app.clone();
    let event_id = playlist_id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        spotify::import_playlist(&paths, &playlist_id, |done, total| {
            let _ = handle.emit(
                "spotify-import-progress",
                serde_json::json!({
                    "kind": "playlist",
                    "playlistId": event_id,
                    "done": done,
                    "total": total,
                }),
            );
        })
    })
    .await
    .map_err(|error| format!("La importación de Spotify se interrumpió: {error}"))?
}

#[tauri::command]
async fn spotify_import_playlists(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    playlist_ids: Vec<String>,
) -> Result<ImportBundle, String> {
    let paths = state.paths.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        spotify::import_playlists(&paths, &playlist_ids, |done, total, name| {
            let _ = handle.emit(
                "spotify-import-progress",
                serde_json::json!({
                    "kind": "selection",
                    "done": done,
                    "total": total,
                    "name": name,
                }),
            );
        })
    })
    .await
    .map_err(|error| format!("La importación de Spotify se interrumpió: {error}"))?
}

#[tauri::command]
async fn spotify_import_library(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<ImportBundle, String> {
    let paths = state.paths.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        spotify::import_library(&paths, |done, total, name| {
            let _ = handle.emit(
                "spotify-import-progress",
                serde_json::json!({
                    "kind": "library",
                    "done": done,
                    "total": total,
                    "name": name,
                }),
            );
        })
    })
    .await
    .map_err(|error| format!("La importación de Spotify se interrumpió: {error}"))?
}

#[tauri::command]
async fn spotify_import_saved(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<ImportBundle, String> {
    let paths = state.paths.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        spotify::import_saved(&paths, |done, total| {
            let _ = handle.emit(
                "spotify-import-progress",
                serde_json::json!({
                    "kind": "saved",
                    "done": done,
                    "total": total,
                }),
            );
        })
    })
    .await
    .map_err(|error| format!("La importación de Me gusta se interrumpió: {error}"))?
}

#[tauri::command]
fn load_user_catalog(state: tauri::State<'_, AppState>) -> UserCatalog {
    let streams = std::fs::read_to_string(&state.paths.catalog_streams)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let playlists = std::fs::read_to_string(&state.paths.catalog_playlists)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    UserCatalog { streams, playlists }
}

#[tauri::command]
fn save_user_catalog(
    state: tauri::State<'_, AppState>,
    streams: Vec<serde_json::Value>,
    playlists: Vec<serde_json::Value>,
) -> Result<(), String> {
    write_json_atomic(&state.paths.catalog_streams, &streams)?;
    write_json_atomic(&state.paths.catalog_playlists, &playlists)?;
    Ok(())
}

#[tauri::command]
fn save_user_playlists(
    state: tauri::State<'_, AppState>,
    playlists: Vec<serde_json::Value>,
) -> Result<(), String> {
    write_json_atomic(&state.paths.catalog_playlists, &playlists)
}

#[tauri::command]
fn save_user_streams(
    state: tauri::State<'_, AppState>,
    streams: Vec<serde_json::Value>,
) -> Result<(), String> {
    write_json_atomic(&state.paths.catalog_streams, &streams)
}

#[tauri::command]
fn load_user_fonts(state: tauri::State<'_, AppState>) -> serde_json::Value {
    std::fs::read_to_string(&state.paths.catalog_fonts)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| serde_json::json!({}))
}

#[tauri::command]
fn save_user_fonts(
    state: tauri::State<'_, AppState>,
    fonts: serde_json::Value,
) -> Result<(), String> {
    write_json_atomic(&state.paths.catalog_fonts, &fonts)
}

#[tauri::command]
fn load_playback_session(state: tauri::State<'_, AppState>) -> serde_json::Value {
    std::fs::read_to_string(&state.paths.session_file)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(serde_json::Value::Null)
}

#[tauri::command]
fn save_playback_session(
    state: tauri::State<'_, AppState>,
    session: serde_json::Value,
) -> Result<(), String> {
    write_json_atomic(&state.paths.session_file, &session)
}

fn write_json_atomic(path: &Path, value: &impl serde::Serialize) -> Result<(), String> {
    paths::write_json_atomic(path, value)
}

#[tauri::command]
async fn fetch_lyrics(
    state: tauri::State<'_, AppState>,
    title: String,
    artist: String,
    album: Option<String>,
    duration: Option<f64>,
) -> Result<LyricsResult, String> {
    let paths = state.paths.clone();
    tauri::async_runtime::spawn_blocking(move || {
        lyrics::fetch(
            &paths,
            &title,
            &artist,
            album.as_deref().unwrap_or(""),
            duration.unwrap_or(0.0),
        )
    })
    .await
    .map_err(|error| format!("La búsqueda de letra se interrumpió: {error}"))?
}

#[derive(Serialize)]
struct PlatformInfo {
    os: &'static str,
    mobile: bool,
    streaming: bool,
    native_dialogs: bool,
    mpris: bool,
}

#[tauri::command]
fn get_platform_info() -> PlatformInfo {
    PlatformInfo {
        os: platform::os_name(),
        mobile: platform::IS_MOBILE,
        streaming: true,
        native_dialogs: !platform::IS_MOBILE,
        mpris: platform::IS_LINUX,
    }
}

#[tauri::command]
fn open_external(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    let lower = trimmed.to_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err("Solo se pueden abrir enlaces web.".into());
    }
    platform::open_url(trimmed)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
const EXPORTIFY_HUD_SCRIPT: &str = r#"(function () {
  var host = '';
  try { host = String(window.location.hostname || '').toLowerCase(); } catch (_) { return; }
  if (!/(^|\.)exportify\.(net|app)$/.test(host)) return;
  function applyDavusicSkin() {
    if (document.getElementById('davusic-exportify-hud-style')) return;
    var style = document.createElement('style');
    style.id = 'davusic-exportify-hud-style';
    style.textContent = [
      ':root { color-scheme: dark !important; }',
      'html, body { background: #090b10 !important; color: #eef2fb !important; font-family: system-ui, -apple-system, sans-serif !important; }',
      'body { padding-top: 52px !important; }',
      '#davusic-exportify-banner { position: fixed; top: 0; left: 0; right: 0; z-index: 2147483647; display: flex; align-items: center; justify-content: space-between; gap: 12px; height: 44px; padding: 0 18px; background: linear-gradient(90deg, rgba(16, 22, 34, 0.96), rgba(14, 29, 34, 0.96)); border-bottom: 1px solid rgba(104, 227, 207, 0.28); color: #eef2fb; font-size: 13px; box-shadow: 0 4px 18px rgba(0, 0, 0, 0.45); backdrop-filter: blur(8px); }',
      '#davusic-exportify-banner strong { color: #68e3cf; font-weight: 700; letter-spacing: 0.02em; }',
      '#davusic-exportify-banner span { opacity: 0.86; }',
      '.card, .table, table, .panel, .modal-content, .list-group-item { background: #111621 !important; color: #eef2fb !important; border-color: rgba(255,255,255,0.09) !important; border-radius: 12px !important; }',
      'table th, table td { color: #dce3f2 !important; border-color: rgba(255,255,255,0.07) !important; vertical-align: middle !important; }',
      'input, select, .form-control { background: #0c1018 !important; color: #eef2fb !important; border: 1px solid rgba(255,255,255,0.14) !important; border-radius: 10px !important; }',
      '.btn-primary, .btn-success, button.btn-outline-secondary:hover, #loginButton { background: #5de0c8 !important; border-color: #5de0c8 !important; color: #071312 !important; font-weight: 700 !important; border-radius: 10px !important; }',
      '.btn-outline-secondary, .btn-secondary { background: rgba(255,255,255,0.07) !important; color: #eef2fb !important; border: 1px solid rgba(255,255,255,0.14) !important; border-radius: 10px !important; }',
      'a { color: #7ae9d4 !important; }'
    ].join('\n');
    (document.head || document.documentElement).appendChild(style);
    if (document.body && !document.getElementById('davusic-exportify-banner')) {
      var banner = document.createElement('div');
      banner.id = 'davusic-exportify-banner';
      banner.innerHTML = '<div><strong>DAVUSIC × EXPORTIFY</strong> &nbsp;<span>Pulsa <b>Export All</b> o <b>Export</b>: Davusic capturará e importará el ZIP o CSV automáticamente.</span></div>';
      document.body.prepend(banner);
    }
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', applyDavusicSkin, { once: true });
  } else {
    applyDavusicSkin();
  }
  setTimeout(applyDavusicSkin, 400);
})();"#;

#[cfg(any(test, not(any(target_os = "android", target_os = "ios"))))]
fn sanitize_exportify_download_name(suggested: Option<&str>, url: &tauri::Url) -> String {
    let raw = suggested
        .unwrap_or("")
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_string();
    let lower = cleaned.to_ascii_lowercase();
    if lower.ends_with(".zip") || lower.ends_with(".csv") {
        return cleaned;
    }
    let url_str = url.as_str().to_ascii_lowercase();
    let ext = if url_str.contains(".zip") || url_str.contains("application/zip") {
        "zip"
    } else {
        "csv"
    };
    if cleaned.is_empty() || cleaned == "download" {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("exportify-{stamp}.{ext}")
    } else {
        format!("{cleaned}.{ext}")
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn unique_inbox_path(inbox: &Path, filename: &str) -> PathBuf {
    let candidate = inbox.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let stem = candidate
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("exportify");
    let ext = candidate
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("csv");
    for idx in 2..=999 {
        let next = inbox.join(format!("{stem}-{idx}.{ext}"));
        if !next.exists() {
            return next;
        }
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    inbox.join(format!("{stem}-{stamp}.{ext}"))
}

/// Abre Exportify en una ventana nativa integrada dentro de Davusic, con estilo oscuro
/// armonizado (sin tocar `accounts.spotify.com` ni exponer IPC) y captura automática
/// de descargas ZIP/CSV directamente hacia el buzón interno de importación.
#[tauri::command]
async fn open_exportify_window(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = (app, state);
        open_external("https://exportify.net/".to_string())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        if let Some(existing) = app.get_webview_window("exportify") {
            let _ = existing.unminimize();
            let _ = existing.set_focus();
            return Ok(());
        }
        let inbox = state.paths.exportify_inbox();
        let _ = std::fs::create_dir_all(&inbox);
        let parsed_url: tauri::Url = "https://exportify.net/"
            .parse()
            .map_err(|error| format!("URL inválida de Exportify: {error}"))?;
        let last_dest: Arc<StdMutex<Option<PathBuf>>> = Arc::new(StdMutex::new(None));
        let capture_app = app.clone();

        tauri::WebviewWindowBuilder::new(
            &app,
            "exportify",
            tauri::WebviewUrl::External(parsed_url),
        )
        .title("Davusic × Exportify")
        .inner_size(1060.0, 740.0)
        .min_inner_size(740.0, 520.0)
        .center()
        .initialization_script(EXPORTIFY_HUD_SCRIPT)
        .on_download(move |_webview, event| match event {
            tauri::webview::DownloadEvent::Requested { url, destination } => {
                let _ = std::fs::create_dir_all(&inbox);
                let name = sanitize_exportify_download_name(
                    destination.file_name().and_then(|n| n.to_str()),
                    &url,
                );
                let target = unique_inbox_path(&inbox, &name);
                *destination = target.clone();
                if let Ok(mut guard) = last_dest.lock() {
                    *guard = Some(target);
                }
                true
            }
            tauri::webview::DownloadEvent::Finished { url, path, success } => {
                let fallback = last_dest.lock().ok().and_then(|mut g| g.take());
                if success {
                    if let Some(final_path) = path.or(fallback) {
                        if final_path.is_file() {
                            let name = final_path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("exportify")
                                .to_string();
                            let _ = capture_app.emit(
                                "exportify-captured",
                                serde_json::json!({
                                    "path": final_path.to_string_lossy().to_string(),
                                    "name": name,
                                    "url": url.as_str(),
                                }),
                            );
                            if let Some(main_win) = capture_app.get_webview_window("main") {
                                let _ = main_win.unminimize();
                                let _ = main_win.set_focus();
                            }
                        }
                    }
                }
                true
            }
            _ => true,
        })
        .build()
        .map_err(|error| format!("No se pudo abrir la ventana integrada de Exportify: {error}"))?;
        Ok(())
    }
}

#[tauri::command]
fn close_exportify_window(app: AppHandle) -> bool {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = app;
        false
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        if let Some(win) = app.get_webview_window("exportify") {
            win.close().is_ok()
        } else {
            false
        }
    }
}

#[tauri::command]
async fn factory_reset(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<FactoryResetReport, String> {
    state.spotify_cancel.store(true, Ordering::SeqCst);
    let _ = state.audio.stop();
    state.mpris.clear();
    *state.config.lock() = Config::default();
    *state.library.lock() = LibrarySnapshot::default();
    state.play_generation.fetch_add(1, Ordering::SeqCst);
    state.data_epoch.fetch_add(1, Ordering::SeqCst);
    youtube::forget_matches();

    let paths = state.paths.clone();
    let mut report = tauri::async_runtime::spawn_blocking(move || reset_storage(&paths))
        .await
        .map_err(|error| format!("El restablecimiento se interrumpió: {error}"))?;

    // WebKit guarda localStorage, cookies y caché fuera de las rutas anteriores.
    // La llamada es asíncrona en WebKitGTK; el frontend limpia también su
    // almacenamiento y recarga la vista desde cero.
    if let Some(window) = app.get_webview_window("main") {
        if let Err(error) = window.clear_all_browsing_data() {
            report
                .warnings
                .push(format!("No se pudo limpiar la caché del WebView: {error}"));
        }
    }
    Ok(report)
}

#[tauri::command]
async fn match_import_tracks(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tracks: Vec<ImportedTrack>,
) -> Result<Vec<ImportMatch>, String> {
    if tracks.is_empty() {
        return Ok(Vec::new());
    }
    let paths = state.paths.clone();
    tauri::async_runtime::spawn_blocking(move || {
        use std::collections::HashMap;
        let total = tracks.len();
        let mut results: Vec<Option<ImportMatch>> = vec![None; total];
        let mut pending_keys: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<usize>> = HashMap::new();

        for (index, track) in tracks.iter().enumerate() {
            if let Some(direct) = youtube::direct_candidate(&track.uri) {
                let candidates = vec![direct.clone()];
                results[index] = Some(ImportMatch {
                    track_id: track.id.clone(),
                    best: Some(direct),
                    candidates,
                    error: None,
                });
                continue;
            }
            if let Some(known) = youtube::cached_match(&paths, &track.title, &track.artist)
                .and_then(|id| youtube::direct_candidate(&id))
            {
                let candidates = vec![known.clone()];
                results[index] = Some(ImportMatch {
                    track_id: track.id.clone(),
                    best: Some(known),
                    candidates,
                    error: None,
                });
                continue;
            }
            let dedup_key = youtube::match_key(&track.title, &track.artist);
            let group_key = if dedup_key.len() < 3 {
                format!("idx:{index}")
            } else {
                dedup_key
            };
            groups
                .entry(group_key.clone())
                .or_insert_with(|| {
                    pending_keys.push(group_key);
                    Vec::new()
                })
                .push(index);
        }

        let already_done = results.iter().filter(|r| r.is_some()).count();
        let done = Arc::new(AtomicUsize::new(already_done));
        for (index, result) in results.iter().enumerate() {
            if let Some(res) = result {
                let track = &tracks[index];
                let _ = app.emit(
                    "import-match-progress",
                    serde_json::json!({
                        "done": already_done,
                        "total": total,
                        "track_id": track.id,
                        "title": track.title,
                        "artist": track.artist,
                        "best": res.best,
                    }),
                );
            }
        }

        if !pending_keys.is_empty() {
            let unique_total = pending_keys.len();
            let workers = unique_total.clamp(1, 4);
            let results = Arc::new(StdMutex::new(results));
            let next = Arc::new(AtomicUsize::new(0));
            // Tope de búsquedas por tanda; el resto se resuelve al reproducir.
            let search_budget = Arc::new(AtomicUsize::new(300));
            let tracks_ref = &tracks;
            let groups_ref = &groups;
            let pending_ref = &pending_keys;

            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let paths = paths.clone();
                    let app = app.clone();
                    let results = results.clone();
                    let next = next.clone();
                    let done = done.clone();
                    let search_budget = search_budget.clone();
                    scope.spawn(move || loop {
                        let group_idx = next.fetch_add(1, Ordering::SeqCst);
                        let Some(group_key) = pending_ref.get(group_idx) else {
                            break;
                        };
                        let indices = &groups_ref[group_key];
                        let rep = &tracks_ref[indices[0]];
                        let mut candidates = Vec::new();
                        let mut error = None;
                        if search_budget
                            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                            .is_ok()
                        {
                            match youtube::resolve_candidates(
                                &paths,
                                &rep.title,
                                &rep.artist,
                                rep.duration,
                            ) {
                                Ok(found) => {
                                    if let Some(top) = found
                                        .first()
                                        .filter(|top| top.score >= youtube::CONFIDENT_SCORE)
                                    {
                                        youtube::remember_match_mem(
                                            &paths,
                                            &rep.title,
                                            &rep.artist,
                                            &top.video_id,
                                        );
                                    }
                                    candidates = found;
                                }
                                Err(message) => error = Some(message),
                            }
                        } else {
                            error = Some(
                                "Se resolverá al pulsar play. No hace falta coincidencia previa."
                                    .into(),
                            );
                        }
                        let best = candidates
                            .first()
                            .filter(|candidate| candidate.score >= youtube::CONFIDENT_SCORE)
                            .cloned();
                        for &idx in indices {
                            let track = &tracks_ref[idx];
                            let result = ImportMatch {
                                track_id: track.id.clone(),
                                best: best.clone(),
                                candidates: candidates.clone(),
                                error: error.clone(),
                            };
                            if let Ok(mut guard) = results.lock() {
                                guard[idx] = Some(result);
                            }
                            let finished = done.fetch_add(1, Ordering::SeqCst) + 1;
                            let _ = app.emit(
                                "import-match-progress",
                                serde_json::json!({
                                    "done": finished,
                                    "total": total,
                                    "track_id": track.id,
                                    "title": track.title,
                                    "artist": track.artist,
                                    "best": best,
                                }),
                            );
                        }
                    });
                }
            });

            youtube::flush_matches(&paths);
            let guard = results
                .lock()
                .map_err(|_| "La búsqueda se bloqueó.".to_string())?;
            return Ok(guard
                .iter()
                .map(|item| {
                    item.clone().unwrap_or(ImportMatch {
                        track_id: String::new(),
                        best: None,
                        candidates: Vec::new(),
                        error: Some("No se pudo buscar esta pista.".into()),
                    })
                })
                .collect());
        }

        Ok(results
            .into_iter()
            .map(|item| {
                item.unwrap_or(ImportMatch {
                    track_id: String::new(),
                    best: None,
                    candidates: Vec::new(),
                    error: Some("No se pudo buscar esta pista.".into()),
                })
            })
            .collect())
    })
    .await
    .map_err(|error| format!("La búsqueda se interrumpió: {error}"))?
}

#[tauri::command]
async fn download_import_tracks(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    items: Vec<DownloadRequest>,
) -> Result<DownloadResult, String> {
    if items.is_empty() {
        return Err("No hay coincidencias seleccionadas para descargar.".into());
    }
    let total_items = items.len();
    let epoch = state.data_epoch.load(Ordering::SeqCst);
    let mut config = state.config.lock().clone();
    let dir = youtube::download_dir(&config, &state.paths);
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("No se pudo crear la carpeta de descargas: {error}"))?;
    let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    if add_unique_folder(&mut config, &canonical) {
        write_config(&state.paths, &config);
        *state.config.lock() = config.clone();
    }
    let paths = state.paths.clone();
    let handle = app.clone();
    let (downloaded, errors, snapshot) = tauri::async_runtime::spawn_blocking(move || {
        let total = items.len();
        let mut downloaded: Vec<DownloadedFile> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let _ = handle.emit(
                "import-download-progress",
                serde_json::json!({
                    "stage": "download",
                    "done": index,
                    "total": total,
                    "key": item.key,
                    "title": item.title,
                    "artist": item.artist,
                    "playlist": item.playlist,
                }),
            );
            match youtube::download_one(&paths, item, &dir) {
                Ok(path) => {
                    let value = path.to_string_lossy().to_string();
                    downloaded.push(DownloadedFile {
                        key: item.key.clone(),
                        path: value.clone(),
                        title: item.title.clone(),
                        artist: item.artist.clone(),
                        playlist: item.playlist.clone(),
                    });
                    let _ = handle.emit(
                        "import-download-progress",
                        serde_json::json!({
                            "stage": "file",
                            "done": index + 1,
                            "total": total,
                            "key": item.key,
                            "title": item.title,
                            "path": value,
                        }),
                    );
                }
                Err(message) => {
                    errors.push(format!("{}: {message}", item.title));
                    let _ = handle.emit(
                        "import-download-progress",
                        serde_json::json!({
                            "stage": "error",
                            "done": index + 1,
                            "total": total,
                            "key": item.key,
                            "title": item.title,
                            "message": message,
                        }),
                    );
                }
            }
        }
        let library = library::scan(&paths, &config, Some(&handle), false);
        (downloaded, errors, library)
    })
    .await
    .map_err(|error| format!("La descarga se interrumpió: {error}"))?;

    if state.data_epoch.load(Ordering::SeqCst) != epoch {
        return Err("El restablecimiento de fábrica canceló la importación.".into());
    }
    library::save_cache(&state.paths, &snapshot);
    *state.library.lock() = snapshot.clone();
    let _ = app.emit("library-updated", snapshot.clone());
    let _ = app.emit(
        "import-download-progress",
        serde_json::json!({
            "stage": "done",
            "done": total_items,
            "total": total_items,
            "downloaded": downloaded.len(),
            "errors": errors.len(),
        }),
    );
    Ok(DownloadResult {
        library: snapshot,
        downloaded,
        errors,
    })
}

// ---------- herramientas de YouTube ----------

#[tauri::command]
fn youtube_tools_status(state: tauri::State<'_, AppState>) -> YoutubeToolsStatus {
    let config = state.config.lock().clone();
    youtube::status(&state.paths, &config)
}

#[tauri::command]
async fn install_ytdlp(state: tauri::State<'_, AppState>) -> Result<YoutubeToolsStatus, String> {
    let paths = state.paths.clone();
    tauri::async_runtime::spawn_blocking(move || youtube::install_ytdlp(&paths))
        .await
        .map_err(|error| format!("La instalación se interrumpió: {error}"))??;
    let config = state.config.lock().clone();
    Ok(youtube::status(&state.paths, &config))
}

// ---------- protocolos locales ----------

fn serve_file(path: Option<PathBuf>, content_type: &str) -> tauri::http::Response<Vec<u8>> {
    match path.and_then(|path| std::fs::read(path).ok()) {
        Some(bytes) => tauri::http::Response::builder()
            .status(200)
            .header("Content-Type", content_type)
            .header("Cache-Control", "public, max-age=31536000, immutable")
            .header("Access-Control-Allow-Origin", "*")
            .body(bytes)
            .unwrap_or_else(|_| tauri::http::Response::new(Vec::new())),
        None => tauri::http::Response::builder()
            .status(404)
            .header("Content-Type", "text/plain")
            .body(b"Not found".to_vec())
            .unwrap_or_else(|_| tauri::http::Response::new(Vec::new())),
    }
}

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "webp" => "image/webp",
        "avif" => "image/avif",
        _ => "image/jpeg",
    }
}

fn resolve_cover_variant(paths: &Paths, name: &str, small: bool) -> Option<PathBuf> {
    if small {
        let small_name = format!("sm-{name}");
        if let Some(cached) = paths.is_cover_file(&small_name) {
            return Some(cached);
        }
        if let Some(full_path) = paths.is_cover_file(name) {
            if let Some(file_name) = full_path.file_name().and_then(|n| n.to_str()) {
                let small_target = paths.covers.join(format!("sm-{file_name}"));
                if let Ok(bytes) = std::fs::read(&full_path) {
                    if let Ok(img) = image::load_from_memory(&bytes) {
                        palette::save_jpeg_thumb_ref(&small_target, &img, 128, 78);
                        if small_target.is_file() {
                            return Some(small_target);
                        }
                    }
                }
            }
            return Some(full_path);
        }
        return None;
    }
    paths.is_cover_file(name)
}

/// Rutas de la app para los protocolos `cover` y `wallpaper`. Se leen del estado
/// porque en móvil dependen del `AppHandle` y se resuelven en `setup`. Tauri crea
/// la ventana antes de `setup` y en Android el WebView pide recursos desde otro
/// hilo, así que se espera un momento si el estado aún no está listo.
fn protocol_paths<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<Arc<Paths>> {
    for _ in 0..60 {
        if let Some(state) = app.try_state::<AppState>() {
            return Some(state.paths.clone());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    None
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let builder = builder.plugin(
        tauri_plugin_opener::Builder::new()
            .open_js_links_on_click(false)
            .build(),
    );

    builder
        .register_asynchronous_uri_scheme_protocol("cover", move |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let raw = request.uri().path().trim_start_matches('/').to_string();
            let small = request
                .uri()
                .query()
                .is_some_and(|q| q.split('&').any(|pair| pair == "s=sm"));
            tauri::async_runtime::spawn_blocking(move || {
                let name = paths::percent_decode(&raw);
                let file = protocol_paths(&app)
                    .and_then(|paths| resolve_cover_variant(&paths, &name, small));
                let mime = file.as_deref().map(mime_for).unwrap_or("image/jpeg");
                responder.respond(serve_file(file, mime));
            });
        })
        .register_asynchronous_uri_scheme_protocol("wallpaper", move |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let raw = request.uri().path().trim_start_matches('/').to_string();
            tauri::async_runtime::spawn_blocking(move || {
                let name = paths::percent_decode(&raw);
                let file = protocol_paths(&app).and_then(|paths| paths.is_theme_file(&name));
                responder.respond(serve_file(file, "image/jpeg"));
            });
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            platform::register_app(&handle);
            let setup_paths = Paths::for_app(&handle);
            let config = read_config(&setup_paths);
            let snapshot = library::load_cache(&setup_paths);
            let audio_settings = audio_settings_from_config(&config);
            let audio = AudioHandle::spawn(handle.clone(), setup_paths.clone(), audio_settings);
            let mpris = MprisHandle::spawn(handle.clone(), audio.clone());
            let state = AppState {
                paths: Arc::new(setup_paths.clone()),
                config: Mutex::new(config.clone()),
                library: Mutex::new(snapshot),
                audio,
                mpris,
                spotify_cancel: Arc::new(AtomicBool::new(false)),
                play_generation: AtomicU64::new(0),
                data_epoch: AtomicU64::new(0),
            };
            app.manage(state);

            if !config.folders.is_empty() {
                let app_handle = handle.clone();
                std::thread::Builder::new()
                    .name("davusic-startup-scan".into())
                    .spawn(move || {
                        let state = app_handle.state::<AppState>();
                        let config = state.config.lock().clone();
                        let cached = state.library.lock().clone();
                        let (snapshot, changed) = library::scan_with_cached(
                            &state.paths,
                            &config,
                            Some(cached),
                            Some(&app_handle),
                            false,
                        );
                        if changed {
                            library::save_cache(&state.paths, &snapshot);
                            *state.library.lock() = snapshot.clone();
                            let _ = app_handle.emit("library-updated", snapshot);
                        }
                    })
                    .ok();
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_local_library,
            add_music_folder,
            add_folder_path,
            remove_music_folder,
            rescan_library,
            show_in_folder,
            play_track,
            prefetch_track,
            queue_next_track,
            clear_next_track,
            get_audio_settings,
            set_audio_settings,
            list_audio_devices,
            pause_playback,
            resume_playback,
            stop_playback,
            seek_playback,
            set_playback_volume,
            get_player_state,
            discover_wallpapers,
            choose_wallpaper_folder,
            import_playlist_file,
            import_exportify_file,
            export_exportify_zip,
            export_exportify_csv,
            parse_playlist_path,
            parse_playlist_paths,
            parse_playlist_bytes,
            exportify_downloads,
            choose_exportify_folder,
            reset_exportify_folder,
            open_exportify_window,
            close_exportify_window,
            parse_playlist_text,
            import_playlist_url,
            match_import_tracks,
            download_import_tracks,
            youtube_tools_status,
            install_ytdlp,
            search_online,
            fetch_lyrics,
            load_user_catalog,
            save_user_catalog,
            save_user_playlists,
            save_user_streams,
            load_user_fonts,
            save_user_fonts,
            load_playback_session,
            save_playback_session,
            spotify_status,
            spotify_save_client_id,
            spotify_logout,
            spotify_login,
            spotify_login_cancel,
            spotify_playlists,
            spotify_import_playlist,
            spotify_import_playlists,
            spotify_import_saved,
            spotify_import_library,
            open_external,
            get_platform_info,
            factory_reset
        ])
        .run(tauri::generate_context!())
        .expect("error while running Davusic");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_reset_removes_app_data_and_keeps_tools() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("davusic-reset-test-{}-{stamp}", std::process::id()));
        let config_dir = root.join("config").join("davusic");
        let cache_dir = root.join("cache").join("davusic");
        let data_dir = root.join("data").join("davusic");
        let webview_data_dir = root.join("data").join("io.github.davo.davusic");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(cache_dir.join("streams")).unwrap();
        std::fs::create_dir_all(data_dir.join("bin")).unwrap();
        std::fs::create_dir_all(&webview_data_dir).unwrap();
        std::fs::create_dir_all(root.join("config").join("auralis")).unwrap();
        std::fs::create_dir_all(root.join("cache").join("auralis")).unwrap();
        std::fs::create_dir_all(root.join("data").join("auralis")).unwrap();
        std::fs::create_dir_all(root.join("data").join("io.github.davo.auralis")).unwrap();
        std::fs::write(config_dir.join("streams.json"), b"{}").unwrap();
        std::fs::write(cache_dir.join("streams").join("demo.ogg"), b"audio").unwrap();
        std::fs::write(data_dir.join("legacy.json"), b"{}").unwrap();
        std::fs::write(data_dir.join("bin").join("yt-dlp"), b"tool").unwrap();
        std::fs::write(
            root.join("config").join("auralis").join("config.json"),
            b"{}",
        )
        .unwrap();
        std::fs::write(
            root.join("cache").join("auralis").join("audio.ogg"),
            b"audio",
        )
        .unwrap();
        std::fs::write(root.join("data").join("auralis").join("store.json"), b"{}").unwrap();
        std::fs::write(
            root.join("data")
                .join("io.github.davo.auralis")
                .join("cache"),
            b"cache",
        )
        .unwrap();

        let paths = Paths {
            config_dir: config_dir.clone(),
            cache_dir: cache_dir.clone(),
            data_dir: data_dir.clone(),
            webview_data_dir,
            config_file: config_dir.join("config.json"),
            library_cache: config_dir.join("library-cache.json"),
            spotify_file: config_dir.join("spotify.json"),
            covers: cache_dir.join("covers"),
            themes: cache_dir.join("themes"),
            tools: data_dir.join("bin"),
            demo_audio: cache_dir.join("demo-audio"),
            streams: cache_dir.join("streams"),
            lyrics: cache_dir.join("lyrics"),
            catalog_streams: config_dir.join("streams.json"),
            catalog_playlists: config_dir.join("playlists.json"),
            catalog_fonts: config_dir.join("fonts.json"),
            session_file: config_dir.join("session.json"),
        };

        let report = reset_storage(&paths);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert!(!config_dir.join("streams.json").exists());
        assert!(!cache_dir.join("streams").join("demo.ogg").exists());
        assert!(!data_dir.join("legacy.json").exists());
        assert!(!root.join("config").join("auralis").exists());
        assert!(!root.join("cache").join("auralis").exists());
        assert!(!root.join("data").join("auralis").exists());
        assert!(!root.join("data").join("io.github.davo.auralis").exists());
        assert!(data_dir.join("bin").join("yt-dlp").is_file());
        assert!(paths.config_dir.is_dir());
        assert!(paths.tools.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn audio_settings_sanitizer_clamps_ranges() {
        let dirty = AudioSettings {
            replay_gain: "ALBUM".into(),
            crossfade_secs: 42.0,
            eq_enabled: true,
            eq_bands: [-30.0, 20.0, f32::NAN, 3.5, -1.0],
            audio_device: Some("  PipeWire  ".into()),
            youtube_codec: "OPUS".into(),
        };
        let clean = sanitize_audio_settings(dirty);
        assert_eq!(clean.replay_gain, "album");
        assert!((clean.crossfade_secs - 8.0).abs() < 1e-6);
        assert!((clean.eq_bands[0] + 12.0).abs() < 1e-6);
        assert!((clean.eq_bands[1] - 12.0).abs() < 1e-6);
        assert_eq!(clean.eq_bands[2], 0.0);
        assert_eq!(clean.audio_device.as_deref(), Some("PipeWire"));
        assert_eq!(clean.youtube_codec, "opus");
    }

    #[test]
    fn exportify_filename_sanitizer_keeps_safe_csv_and_zip() {
        let url: tauri::Url = "https://exportify.net/blob/demo".parse().unwrap();
        assert_eq!(
            sanitize_exportify_download_name(Some("../evil/../../playlists.zip"), &url),
            "playlists.zip"
        );
        assert_eq!(
            sanitize_exportify_download_name(Some("Liked Songs.csv"), &url),
            "Liked Songs.csv"
        );
    }
}
