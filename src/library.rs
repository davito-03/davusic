// Escaneo de la biblioteca local y extracción de carátulas.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::prelude::Accessor;
use tauri::{AppHandle, Emitter};
use walkdir::WalkDir;

use crate::models::{Album, Artist, Config, FolderInfo, LibrarySnapshot, Track};
use crate::palette;
use crate::paths::{self, Paths};

#[derive(Clone, Debug, Default)]
struct CoverInfo {
    url: String,
    accent: String,
    accent2: String,
}

struct AlbumAgg {
    album: Album,
    tracks: Vec<(u32, u32, String)>,
}

struct ArtistAgg {
    artist: Artist,
    albums: HashSet<String>,
}

pub fn load_cache(paths: &Paths) -> LibrarySnapshot {
    fs::read_to_string(&paths.library_cache)
        .ok()
        .and_then(|raw| serde_json::from_str::<LibrarySnapshot>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_cache(paths: &Paths, library: &LibrarySnapshot) {
    let _ = paths::write_json_atomic(&paths.library_cache, library);
}

fn emit_progress(app: Option<&AppHandle>, done: usize, total: usize, current: &str) {
    if let Some(app) = app {
        let _ = app.emit(
            "library-scan-progress",
            serde_json::json!({
                "stage": "scan",
                "done": done,
                "total": total,
                "processed": done,
                "current": current
            }),
        );
    }
}

/// Estado compartido por los hilos de un escaneo.
struct ScanShared {
    /// Carátula de carpeta (cover.jpg…) ya resuelta para cada directorio.
    folders: parking_lot::Mutex<HashMap<PathBuf, Option<CoverInfo>>>,
    /// Carátulas ya procesadas en este escaneo, por hash de contenido: las
    /// pistas de un mismo álbum llevan la misma imagen incrustada.
    images: parking_lot::Mutex<HashMap<u64, CoverInfo>>,
}

/// Fecha de modificación (segundos) y tamaño, la huella barata de un archivo.
fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((modified, meta.len()))
}

/// Una pista de la caché sigue valiendo si el archivo no ha cambiado y su
/// carátula extraída sigue en disco.
///
/// La carátula se reconoce en sus dos formas (`cover://localhost/…` en Linux y
/// macOS, `http://cover.localhost/…` en Windows y Android). Antes solo se
/// aceptaba la primera y en Windows se releían todas las etiquetas y carátulas
/// en cada arranque.
fn still_valid(paths: &Paths, cached: &Track, path: &Path) -> bool {
    let Some((modified, size)) = file_stamp(path) else {
        return false;
    };
    if size == 0 || cached.file_size != size || cached.added_at != modified {
        return false;
    }
    cached.cover.is_empty() || paths.cover_file_from_url(&cached.cover).is_some()
}

/// Reescribe la URL de la carátula con el origen de esta plataforma (una caché
/// creada con otra versión puede traer la forma equivocada).
fn with_platform_cover(paths: &Paths, mut track: Track) -> Track {
    if let Some(name) = paths
        .cover_file_from_url(&track.cover)
        .and_then(|file| file.file_name().map(|n| n.to_string_lossy().to_string()))
    {
        let url = paths.cover_url(&name);
        if url != track.cover {
            track.cover = url;
        }
    }
    track
}

/// Lee las etiquetas y carátulas de archivos sueltos (abiertos con Davusic desde el
/// gestor de archivos o la línea de órdenes) sin añadir su carpeta a la biblioteca.
/// Las rutas se canonicalizan como en el escaneo, así que un archivo que ya está en
/// la biblioteca conserva el mismo ID.
pub fn read_files(paths: &Paths, files: &[PathBuf]) -> Vec<Track> {
    let shared = ScanShared {
        folders: parking_lot::Mutex::new(HashMap::new()),
        images: parking_lot::Mutex::new(HashMap::new()),
    };
    let mut seen = HashSet::new();
    files
        .iter()
        .filter(|path| path.is_file() && paths::audio_extension(path))
        .map(|path| fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
        .filter(|path| seen.insert(path.clone()))
        .filter_map(|path| read_track(paths, &path, &shared))
        .collect()
}

/// Escanea las carpetas configuradas. Si `force` es falso se reutilizan de la
/// caché las pistas cuyos archivos no han cambiado, de modo que un arranque
/// normal no vuelve a leer etiquetas ni a decodificar carátulas.
pub fn scan(
    paths: &Paths,
    config: &Config,
    app: Option<&AppHandle>,
    force: bool,
) -> LibrarySnapshot {
    scan_with_cached(paths, config, None, app, force).0
}

/// Variante incremental que reutiliza una caché ya cargada en memoria e indica
/// si el catálogo local cambió respecto a esa referencia.
pub fn scan_with_cached(
    paths: &Paths,
    config: &Config,
    preloaded: Option<LibrarySnapshot>,
    app: Option<&AppHandle>,
    force: bool,
) -> (LibrarySnapshot, bool) {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut folder_counts: HashMap<String, u64> = HashMap::new();

    for raw in &config.folders {
        let root = PathBuf::from(raw);
        if !root.is_dir() {
            continue;
        }
        let mut count = 0u64;
        for entry in WalkDir::new(&root)
            .follow_links(true)
            .max_depth(14)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.into_path();
            if !paths::audio_extension(&path) {
                continue;
            }
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if seen.insert(canonical.clone()) {
                files.push(canonical);
                count += 1;
            }
        }
        folder_counts.insert(raw.clone(), count);
    }

    let total = files.len();
    emit_progress(app, 0, total, "");

    let previous = if force {
        LibrarySnapshot::default()
    } else {
        preloaded.unwrap_or_else(|| load_cache(paths))
    };
    let prev_track_count = previous.tracks.len();
    let prev_folders = previous.folders;
    let mut known: HashMap<String, Track> = previous
        .tracks
        .into_iter()
        .map(|track| (track.path.clone(), track))
        .collect();
    // Cada archivo recibe su pista de la caché (si la hay) antes de repartir
    // el trabajo, para que los hilos no compitan por el mapa.
    let jobs: Vec<(PathBuf, Option<Track>)> = files
        .into_iter()
        .map(|path| {
            let cached = known.remove(path.to_string_lossy().as_ref());
            (path, cached)
        })
        .collect();
    drop(known);

    let shared = ScanShared {
        folders: parking_lot::Mutex::new(HashMap::new()),
        images: parking_lot::Mutex::new(HashMap::new()),
    };
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let any_recomputed = std::sync::atomic::AtomicBool::new(false);
    let slots: parking_lot::Mutex<Vec<Option<Track>>> =
        parking_lot::Mutex::new((0..total).map(|_| None).collect());
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 8)
        .min(total.max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some((path, cached)) = jobs.get(index) else {
                    break;
                };
                let track = match cached {
                    Some(track) if still_valid(paths, track, path) => {
                        Some(with_platform_cover(paths, track.clone()))
                    }
                    _ => {
                        any_recomputed.store(true, Ordering::Relaxed);
                        read_track(paths, path, &shared)
                    }
                };
                if track.is_some() {
                    slots.lock()[index] = track;
                }
                let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                // Un evento por archivo satura la interfaz en bibliotecas grandes.
                if finished.is_multiple_of(24) || finished == total {
                    emit_progress(
                        app,
                        finished,
                        total,
                        path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                    );
                }
            });
        }
    });
    let mut tracks: Vec<Track> = slots.into_inner().into_iter().flatten().collect();

    tracks.sort_by_cached_key(|t| {
        (
            t.artist.to_lowercase(),
            t.album.to_lowercase(),
            t.disc_number.unwrap_or(1),
            t.track_number.unwrap_or(0),
            t.title.to_lowercase(),
        )
    });

    let mut albums: HashMap<String, AlbumAgg> = HashMap::new();
    let mut artists: HashMap<String, ArtistAgg> = HashMap::new();

    for track in &tracks {
        let album_entry = albums
            .entry(track.album_id.clone())
            .or_insert_with(|| AlbumAgg {
                album: Album {
                    id: track.album_id.clone(),
                    title: track.album.clone(),
                    artist: track.album_artist.clone(),
                    artist_id: track.artist_id.clone(),
                    year: track.year,
                    cover: track.cover.clone(),
                    accent: track.accent.clone(),
                    accent2: track.accent2.clone(),
                    genre: track.genre.clone(),
                    track_ids: Vec::new(),
                    added_at: track.added_at,
                },
                tracks: Vec::new(),
            });
        if album_entry.album.cover.is_empty() && !track.cover.is_empty() {
            album_entry.album.cover = track.cover.clone();
            album_entry.album.accent = track.accent.clone();
            album_entry.album.accent2 = track.accent2.clone();
        }
        if album_entry.album.year.is_none() {
            album_entry.album.year = track.year;
        }
        album_entry.tracks.push((
            track.disc_number.unwrap_or(1),
            track.track_number.unwrap_or(0),
            track.id.clone(),
        ));

        let artist_entry = artists
            .entry(track.artist_id.clone())
            .or_insert_with(|| ArtistAgg {
                artist: Artist {
                    id: track.artist_id.clone(),
                    name: track.artist.clone(),
                    cover: track.cover.clone(),
                    accent: track.accent.clone(),
                    accent2: track.accent2.clone(),
                    genres: Vec::new(),
                    track_ids: Vec::new(),
                    album_count: 0,
                },
                albums: HashSet::new(),
            });
        if artist_entry.artist.cover.is_empty() && !track.cover.is_empty() {
            artist_entry.artist.cover = track.cover.clone();
            artist_entry.artist.accent = track.accent.clone();
            artist_entry.artist.accent2 = track.accent2.clone();
        }
        if !track.genre.is_empty() && !artist_entry.artist.genres.contains(&track.genre) {
            artist_entry.artist.genres.push(track.genre.clone());
        }
        artist_entry.artist.track_ids.push(track.id.clone());
        artist_entry.albums.insert(track.album_id.clone());
    }

    let mut album_list: Vec<Album> = albums
        .into_values()
        .map(|mut agg| {
            agg.tracks.sort();
            agg.album.track_ids = agg.tracks.into_iter().map(|(_, _, id)| id).collect();
            agg.album
        })
        .collect();
    album_list.sort_by_cached_key(|a| (a.artist.to_lowercase(), a.title.to_lowercase()));

    let mut artist_list: Vec<Artist> = artists
        .into_values()
        .map(|mut agg| {
            agg.artist.album_count = agg.albums.len() as u32;
            agg.artist.track_ids.sort();
            agg.artist
        })
        .collect();
    artist_list.sort_by_cached_key(|a| a.name.to_lowercase());

    let folders: Vec<FolderInfo> = config
        .folders
        .iter()
        .map(|raw| FolderInfo {
            path: raw.clone(),
            name: Path::new(raw)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(raw)
                .to_string(),
            track_count: *folder_counts.get(raw).unwrap_or(&0),
        })
        .collect();

    let changed = force
        || any_recomputed.load(Ordering::Relaxed)
        || tracks.len() != prev_track_count
        || folders.len() != prev_folders.len()
        || folders
            .iter()
            .zip(prev_folders.iter())
            .any(|(a, b)| a.path != b.path || a.track_count != b.track_count);

    if let Some(app) = app {
        let _ = app.emit(
            "library-scan-progress",
            serde_json::json!({ "stage": "done", "done": total, "total": total }),
        );
        let _ = app.emit(
            "library-scan-finished",
            serde_json::json!({ "tracks": tracks.len(), "changed": changed }),
        );
    }

    (
        LibrarySnapshot {
            tracks,
            albums: album_list,
            artists: artist_list,
            folders,
        },
        changed,
    )
}

fn read_track(paths: &Paths, path: &Path, shared: &ScanShared) -> Option<Track> {
    let tagged = lofty::read_from_path(path).ok();
    let (
        tag_title,
        tag_artist,
        tag_album,
        tag_album_artist,
        tag_genre,
        tag_year,
        tag_track,
        tag_disc,
    ) = if let Some(file) = tagged.as_ref() {
        let tag = file.primary_tag().or_else(|| file.first_tag());
        match tag {
            Some(tag) => {
                let title = tag
                    .title()
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default();
                let artist = tag
                    .artist()
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default();
                let album = tag
                    .album()
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default();
                let album_artist = tag
                    .get_string(lofty::tag::ItemKey::AlbumArtist)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or(&artist)
                    .to_string();
                let genre = tag
                    .genre()
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default();
                let year = tag
                    .date()
                    .map(|date| u32::from(date.year))
                    .filter(|v| *v > 0);
                (
                    title,
                    artist,
                    album,
                    album_artist,
                    genre,
                    year,
                    tag.track(),
                    tag.disk(),
                )
            }
            None => Default::default(),
        }
    } else {
        (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            None,
            None,
            None,
        )
    };

    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Sin título")
        .to_string();
    let title = if tag_title.is_empty() {
        fallback_title
    } else {
        tag_title
    };
    let artist = if tag_artist.is_empty() {
        "Artista desconocido".to_string()
    } else {
        tag_artist
    };
    let album = if tag_album.is_empty() {
        "Sin álbum".to_string()
    } else {
        tag_album
    };
    let album_artist = if tag_album_artist.is_empty() {
        artist.clone()
    } else {
        tag_album_artist
    };

    let properties = tagged.as_ref().map(|file| file.properties());
    let duration = properties
        .map(|p| p.duration().as_secs_f64())
        .unwrap_or(0.0);
    let sample_rate = properties.and_then(|p| p.sample_rate()).unwrap_or(0);
    let bit_depth = properties.and_then(|p| p.bit_depth()).unwrap_or(0) as u32;
    let format = properties
        .and_then(|p| p.audio_bitrate())
        .map(|bitrate| format!("{} · {} kbps", paths::format_label(path), bitrate / 1000))
        .unwrap_or_else(|| paths::format_label(path));

    let cover = cover_for(paths, path, tagged.as_ref(), shared);
    let path_string = path.to_string_lossy().to_string();
    let id = paths::stable_id("track", &path_string);
    let album_artist_key = fold(&album_artist);
    let album_id = paths::stable_id(
        "album",
        &format!("{album_artist_key}\u{1f}{}", fold(&album)),
    );
    let artist_id = paths::stable_id("artist", &fold(&artist));
    let (added_at, file_size) = file_stamp(path).unwrap_or_else(|| {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        (now, 0)
    });

    let (cover_url, accent, accent2) = cover
        .map(|c| (c.url, c.accent, c.accent2))
        .unwrap_or_else(|| (String::new(), "#ffa094".to_string(), "#80e5d2".to_string()));
    let (replay_gain_db, replay_gain_peak, replay_gain_album_db, replay_gain_album_peak) =
        extract_replay_gain(tagged.as_ref());

    Some(Track {
        id,
        title,
        artist,
        album,
        album_artist,
        year: tag_year,
        genre: tag_genre,
        duration,
        path: path_string,
        cover: cover_url,
        accent,
        accent2,
        track_number: tag_track,
        disc_number: tag_disc,
        format,
        sample_rate,
        bit_depth,
        album_id,
        artist_id,
        added_at,
        source: "local".into(),
        uri: String::new(),
        file_size,
        replay_gain_db,
        replay_gain_peak,
        replay_gain_album_db,
        replay_gain_album_peak,
    })
}

fn cover_for(
    paths: &Paths,
    audio_path: &Path,
    tagged: Option<&lofty::file::TaggedFile>,
    shared: &ScanShared,
) -> Option<CoverInfo> {
    if let Some(tagged) = tagged {
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            if let Some(picture) = tag.pictures().first() {
                if let Some(info) = store_image(paths, picture.data(), shared) {
                    return Some(info);
                }
            }
        }
    }

    let folder = audio_path.parent()?;
    if let Some(cached) = shared.folders.lock().get(folder) {
        return cached.clone();
    }

    let mut result = None;
    let names = [
        "cover",
        "folder",
        "front",
        "album",
        "artwork",
        "portada",
        "caratula",
        "carátula",
    ];
    let extensions = ["jpg", "jpeg", "png", "webp", "avif"];
    'outer: for name in names {
        for ext in extensions {
            let candidate = folder.join(format!("{name}.{ext}"));
            if candidate.is_file() {
                if let Ok(bytes) = fs::read(&candidate) {
                    if let Some(info) = store_image(paths, &bytes, shared) {
                        result = Some(info);
                        break 'outer;
                    }
                }
            }
        }
    }
    shared
        .folders
        .lock()
        .insert(folder.to_path_buf(), result.clone());
    result
}

fn store_image(paths: &Paths, bytes: &[u8], shared: &ScanShared) -> Option<CoverInfo> {
    if bytes.len() < 32 {
        return None;
    }
    // Un hash barato del contenido evita decodificar y reescribir la misma carátula.
    let hash = paths::stable_hash(&format!("{}:{}", bytes.len(), {
        let step = (bytes.len() / 4096).max(1);
        let mut h = 0u64;
        let mut i = 0;
        while i < bytes.len() {
            h = h.wrapping_mul(31).wrapping_add(u64::from(bytes[i]));
            i += step;
        }
        h
    }));
    if let Some(known) = shared.images.lock().get(&hash) {
        return Some(known.clone());
    }
    let image = image::load_from_memory(bytes).ok()?;
    let (accent, accent2) = palette::cover_colors(&image);
    let name = format!("cover-{hash:016x}.jpg");
    let target = paths.covers.join(&name);
    if !target.is_file() {
        palette::save_jpeg_thumb_ref(&target, &image, 512, 84);
    }
    let small_target = paths.covers.join(format!("sm-{name}"));
    if !small_target.is_file() {
        palette::save_jpeg_thumb_ref(&small_target, &image, 128, 78);
    }
    let info = CoverInfo {
        url: paths.cover_url(&name),
        accent,
        accent2,
    };
    shared.images.lock().insert(hash, info.clone());
    Some(info)
}

fn parse_rg_db(raw: &str) -> Option<f32> {
    let cleaned = raw
        .trim()
        .to_ascii_lowercase()
        .replace("db", "")
        .replace(',', ".");
    let value: f32 = cleaned.trim().parse().ok()?;
    if value.is_finite() {
        Some(value.clamp(-24.0, 18.0))
    } else {
        None
    }
}

fn parse_rg_peak(raw: &str) -> Option<f32> {
    let cleaned = raw.trim().replace(',', ".");
    let value: f32 = cleaned.trim().parse().ok()?;
    if value.is_finite() && value > 0.0 {
        Some(value.clamp(0.01, 2.0))
    } else {
        None
    }
}

fn extract_replay_gain(
    tagged: Option<&lofty::file::TaggedFile>,
) -> (Option<f32>, Option<f32>, Option<f32>, Option<f32>) {
    let Some(file) = tagged else {
        return (None, None, None, None);
    };
    let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) else {
        return (None, None, None, None);
    };
    let track_gain = tag
        .get_string(lofty::tag::ItemKey::ReplayGainTrackGain)
        .and_then(parse_rg_db);
    let track_peak = tag
        .get_string(lofty::tag::ItemKey::ReplayGainTrackPeak)
        .and_then(parse_rg_peak);
    let album_gain = tag
        .get_string(lofty::tag::ItemKey::ReplayGainAlbumGain)
        .and_then(parse_rg_db);
    let album_peak = tag
        .get_string(lofty::tag::ItemKey::ReplayGainAlbumPeak)
        .and_then(parse_rg_peak);
    (track_gain, track_peak, album_gain, album_peak)
}

fn fold(value: &str) -> String {
    paths::fold_text(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(label: &str) -> (PathBuf, Paths) {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "davusic-library-{label}-{}-{stamp}",
            std::process::id()
        ));
        let config_dir = root.join("config");
        let cache_dir = root.join("cache");
        let paths = Paths {
            config_dir: config_dir.clone(),
            cache_dir: cache_dir.clone(),
            data_dir: root.join("data"),
            webview_data_dir: root.join("webview"),
            config_file: config_dir.join("config.json"),
            library_cache: config_dir.join("library-cache.json"),
            spotify_file: config_dir.join("spotify.json"),
            covers: cache_dir.join("covers"),
            themes: cache_dir.join("themes"),
            tools: root.join("data").join("bin"),
            demo_audio: cache_dir.join("demo-audio"),
            streams: cache_dir.join("streams"),
            lyrics: cache_dir.join("lyrics"),
            catalog_streams: config_dir.join("streams.json"),
            catalog_playlists: config_dir.join("playlists.json"),
            catalog_fonts: config_dir.join("fonts.json"),
            session_file: config_dir.join("session.json"),
            user_state: config_dir.join("user-state.json"),
        };
        paths.ensure_layout();
        (root, paths)
    }

    /// WAV PCM mínimo (silencio) que lofty y Symphonia saben leer.
    fn write_wav(path: &Path, seconds: u32) {
        let rate = 8000u32;
        let data_len = rate * seconds * 2;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.resize(bytes.len() + data_len as usize, 0);
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn opened_files_are_read_without_touching_the_library() {
        let (root, paths) = temp_paths("opened");
        let song = root.join("Artista - Canción abierta.wav");
        write_wav(&song, 2);
        let image = root.join("portada.jpg");
        fs::write(&image, b"no es audio").unwrap();
        let tracks = read_files(
            &paths,
            &[
                song.clone(),
                image,
                song.clone(),
                root.join("no-existe.mp3"),
            ],
        );
        assert_eq!(tracks.len(), 1, "solo el WAV, una vez: {tracks:?}");
        let track = &tracks[0];
        assert!(!track.id.is_empty());
        assert!(track.duration > 1.5, "duración {}", track.duration);
        assert_eq!(
            PathBuf::from(&track.path),
            fs::canonicalize(&song).unwrap(),
            "misma ruta canónica que el escaneo"
        );
        assert!(
            !paths.library_cache.exists(),
            "no escribe la caché de la biblioteca"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cached_tracks_stay_valid_with_either_cover_url_form() {
        let (root, paths) = temp_paths("cover-forms");
        let audio = root.join("tema.mp3");
        fs::write(&audio, b"no es audio real, solo un archivo con contenido").unwrap();
        fs::write(paths.covers.join("cover-0123456789abcdef.jpg"), b"jpeg").unwrap();
        let (modified, size) = file_stamp(&audio).unwrap();
        let mut track = Track {
            path: audio.to_string_lossy().to_string(),
            added_at: modified,
            file_size: size,
            ..Default::default()
        };
        for cover in [
            "cover://localhost/cover-0123456789abcdef.jpg",
            "http://cover.localhost/cover-0123456789abcdef.jpg",
            "",
        ] {
            track.cover = cover.to_string();
            assert!(still_valid(&paths, &track, &audio), "{cover}");
        }
        track.cover = "cover://localhost/cover-ffffffffffffffff.jpg".into();
        assert!(!still_valid(&paths, &track, &audio), "carátula borrada");
        track.cover = "http://cover.localhost/cover-0123456789abcdef.jpg".into();
        let normalized = with_platform_cover(&paths, track.clone());
        assert_eq!(
            normalized.cover,
            paths.cover_url("cover-0123456789abcdef.jpg"),
            "la URL se adapta a la plataforma"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
