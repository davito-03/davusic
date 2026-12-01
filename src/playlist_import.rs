// Importación de playlists desde ZIP, CSV, JSON, M3U, Spotify y YouTube Music.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::models::{
    ExportifyDownload, ExportifyDownloads, ImportBundle, ImportedPlaylist, ImportedTrack,
};
use crate::paths;

/// Formato mínimo que comparte la interfaz con el exportador. Exportify usa
/// estos mismos nombres de columna, así que el CSV resultante se puede volver
/// a abrir aquí o en cualquier hoja de cálculo.
#[derive(Clone, Debug, Deserialize, Default)]
pub struct ExportPlaylist {
    pub name: String,
    #[serde(default)]
    pub tracks: Vec<ExportTrack>,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct ExportTrack {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub uri: String,
    /// Ruta local del archivo (solo para M3U8; Exportify no la usa).
    #[serde(default)]
    pub path: String,
}

const EXPORT_HEADER: [&str; 6] = [
    "Track Name",
    "Artist Name(s)",
    "Album Name",
    "Duration (ms)",
    "Track URI",
    "Playlist Name",
];

fn exportify_csv_bytes(playlist: &ExportPlaylist) -> Result<Vec<u8>, String> {
    let mut writer = csv::WriterBuilder::new().from_writer(Vec::new());
    writer
        .write_record(EXPORT_HEADER)
        .map_err(|error| format!("No se pudo preparar el CSV: {error}"))?;
    for track in &playlist.tracks {
        let title = track.title.trim();
        if title.is_empty() {
            continue;
        }
        let duration_ms = (track.duration.max(0.0) * 1000.0).round() as i64;
        writer
            .write_record([
                title,
                track.artist.trim(),
                track.album.trim(),
                &duration_ms.to_string(),
                track.uri.trim(),
                playlist.name.trim(),
            ])
            .map_err(|error| format!("No se pudo escribir el CSV: {error}"))?;
    }
    writer
        .into_inner()
        .map_err(|error| format!("No se pudo cerrar el CSV: {error}"))
}

fn safe_export_name(name: &str, index: usize) -> String {
    let mut out = String::new();
    for ch in name.trim().chars().take(90) {
        if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            out.push('-');
        } else {
            out.push(ch);
        }
    }
    let out = out.trim_matches(|ch: char| ch.is_whitespace() || ch == '.');
    if out.is_empty() {
        format!("Playlist {}", index + 1)
    } else {
        out.to_string()
    }
}

fn write_exportify_zip(path: &Path, playlists: &[ExportPlaylist]) -> Result<(), String> {
    let file = fs::File::create(path)
        .map_err(|error| format!("No se pudo crear el ZIP de exportación: {error}"))?;
    let mut archive = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    let mut used = HashSet::new();
    for (index, playlist) in playlists.iter().enumerate() {
        let base = safe_export_name(&playlist.name, index);
        let mut filename = format!("{base}.csv");
        let mut counter = 2;
        while !used.insert(filename.to_lowercase()) {
            filename = format!("{base} {counter}.csv");
            counter += 1;
        }
        let bytes = exportify_csv_bytes(playlist)?;
        archive
            .start_file(filename, options)
            .map_err(|error| format!("No se pudo añadir el CSV al ZIP: {error}"))?;
        archive
            .write_all(&bytes)
            .map_err(|error| format!("No se pudo escribir el ZIP: {error}"))?;
    }
    archive
        .finish()
        .map(|_| ())
        .map_err(|error| format!("No se pudo cerrar el ZIP: {error}"))
}

fn write_exportify_csv(path: &Path, playlist: &ExportPlaylist) -> Result<(), String> {
    let bytes = exportify_csv_bytes(playlist)?;
    fs::write(path, bytes).map_err(|error| format!("No se pudo guardar el CSV: {error}"))
}

pub fn save_exportify_zip(path: &Path, playlists: &[ExportPlaylist]) -> Result<(), String> {
    if playlists.is_empty() {
        return Err("No hay playlists para exportar.".into());
    }
    write_exportify_zip(path, playlists)
}

pub fn save_exportify_csv(path: &Path, playlist: &ExportPlaylist) -> Result<(), String> {
    if playlist.tracks.is_empty() {
        return Err("La playlist no tiene canciones para exportar.".into());
    }
    write_exportify_csv(path, playlist)
}

// ---------- M3U8 ----------

/// Texto en una sola línea: un salto de línea dentro del título rompería la lista.
fn one_line(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Dónde puede encontrar la canción otro reproductor: el archivo local o el
/// enlace de YouTube. Los enlaces de Spotify solo son metadatos y no sirven.
fn m3u_location(track: &ExportTrack) -> Option<String> {
    let path = track.path.trim();
    if !path.is_empty() && Path::new(path).is_absolute() && !path.contains(['\n', '\r']) {
        return Some(path.to_string());
    }
    let uri = track.uri.trim();
    if let Some(url) = crate::youtube::canonical_watch_url(uri) {
        return Some(url);
    }
    let lower = uri.to_ascii_lowercase();
    if (lower.starts_with("https://") || lower.starts_with("http://"))
        && !crate::youtube::is_metadata_only(uri)
        && !uri.contains(char::is_whitespace)
    {
        return Some(uri.to_string());
    }
    None
}

/// Lista M3U8 extendida (UTF-8) legible por VLC, mpv, foobar2000, Strawberry o
/// el propio importador de Davusic. Devuelve el texto y cuántas pistas incluye.
pub fn m3u8_text(playlist: &ExportPlaylist) -> (String, usize) {
    let mut out = String::from("#EXTM3U\n");
    let name = one_line(&playlist.name);
    if !name.is_empty() {
        out.push_str(&format!("#PLAYLIST:{name}\n"));
    }
    let mut written = 0;
    for track in &playlist.tracks {
        let Some(location) = m3u_location(track) else {
            continue;
        };
        let title = one_line(&track.title);
        let artist = one_line(&track.artist);
        let label = match (artist.is_empty(), title.is_empty()) {
            (_, true) => continue,
            (true, false) => title,
            (false, false) => format!("{artist} - {title}"),
        };
        let seconds = if track.duration.is_finite() && track.duration > 0.0 {
            track.duration.round() as i64
        } else {
            -1
        };
        out.push_str(&format!("#EXTINF:{seconds},{label}\n{location}\n"));
        written += 1;
    }
    (out, written)
}

pub fn save_m3u8(path: &Path, playlist: &ExportPlaylist) -> Result<usize, String> {
    let (text, written) = m3u8_text(playlist);
    if written == 0 {
        return Err(
            "Ninguna canción de esta playlist tiene un archivo local o un enlace de YouTube que otro reproductor pueda abrir."
                .into(),
        );
    }
    fs::write(path, text.as_bytes())
        .map_err(|error| format!("No se pudo guardar la lista M3U8: {error}"))?;
    Ok(written)
}

fn playlist_name_from_stem(stem: &str) -> String {
    let cleaned: String = stem
        .replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        "Playlist importada".into()
    } else if is_liked_collection_name(&cleaned) {
        "Me gusta".into()
    } else {
        cleaned
    }
}

pub fn parse_file(path: &Path) -> Result<ImportBundle, String> {
    if !path.is_file() {
        return Err(format!("No existe el archivo: {}", path.display()));
    }
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // Exportify nombra cada CSV con el nombre de la playlist y guiones bajos.
    let name = playlist_name_from_stem(
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Playlist importada"),
    );
    let mut bundle = if extension == "zip" {
        parse_zip(path)?
    } else {
        let bytes =
            fs::read(path).map_err(|error| format!("No se pudo leer el archivo: {error}"))?;
        let content = String::from_utf8_lossy(&bytes);
        let playlists = match extension.as_str() {
            "json" => parse_json(&content, &name, &name),
            "csv" | "tsv" => parse_csv(&content, &name, &name),
            _ => parse_text(&content, &name),
        };
        ImportBundle {
            playlists,
            origin: path.to_string_lossy().to_string(),
            ..Default::default()
        }
    };
    bundle.origin = path.to_string_lossy().to_string();
    finish(bundle)
}

/// Lee varios archivos y los presenta como una sola importación.
pub fn parse_files(paths: &[std::path::PathBuf]) -> Result<ImportBundle, String> {
    match paths {
        [] => return Err("No hay archivos que importar.".into()),
        [single] => return parse_file(single),
        _ => {}
    }
    let mut merged = ImportBundle {
        origin: format!("Exportify · {} archivos", paths.len()),
        ..Default::default()
    };
    let mut first_error = None;
    for path in paths {
        match parse_file(path) {
            Ok(mut bundle) => {
                merged.playlists.append(&mut bundle.playlists);
                merged.warnings.append(&mut bundle.warnings);
            }
            Err(error) => {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                merged.warnings.push(format!("{name}: {error}"));
                first_error.get_or_insert(error);
            }
        }
    }
    if merged.playlists.is_empty() {
        return Err(first_error
            .unwrap_or_else(|| "Los archivos no contenían playlists reconocibles.".into()));
    }
    finish(merged)
}

// ---------- descargas de Exportify ----------

const MAX_PLAYLIST_FILE: u64 = 64 * 1024 * 1024;

/// Exportify (y la exportación de Davusic) siempre encabezan sus CSV con estas
/// columnas. Sirve para no confundir cualquier otro CSV de Descargas con una playlist.
fn is_exportify_header(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    let first = head
        .trim_start_matches('\u{feff}')
        .lines()
        .next()
        .unwrap_or("")
        .to_lowercase();
    (first.contains("track uri") || first.contains("spotify track uri"))
        && first.contains("track name")
}

fn is_exportify_file(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    match extension.as_str() {
        "csv" => {
            let mut head = Vec::with_capacity(4096);
            file.take(4096).read_to_end(&mut head).is_ok() && is_exportify_header(&head)
        }
        "zip" => {
            let Ok(mut archive) = zip::ZipArchive::new(file) else {
                return false;
            };
            let mut checked = 0;
            for index in 0..archive.len().min(400) {
                let Ok(entry) = archive.by_index(index) else {
                    continue;
                };
                let name = entry.name().to_ascii_lowercase();
                if entry.is_dir() || !name.ends_with(".csv") || name.contains("__macosx") {
                    continue;
                }
                let mut head = Vec::with_capacity(4096);
                if entry.take(4096).read_to_end(&mut head).is_ok() && is_exportify_header(&head) {
                    return true;
                }
                checked += 1;
                if checked >= 5 {
                    break;
                }
            }
            false
        }
        _ => false,
    }
}

#[derive(Clone, Debug)]
struct ExportifyMeta {
    playlists: u32,
    tracks: u32,
    kind: String,
    playlist_names: Vec<String>,
    has_liked: bool,
}

/// Resultado ya calculado por archivo: (modificación, tamaño) → metadatos resumidos.
type DownloadCache = HashMap<std::path::PathBuf, (u64, u64, Option<ExportifyMeta>)>;
static DOWNLOAD_CACHE: parking_lot::Mutex<Option<DownloadCache>> = parking_lot::Mutex::new(None);

/// Nombres con los que Spotify, Exportify o YouTube Music llaman a la lista de
/// canciones marcadas con «Me gusta».
///
/// Basta el nombre exacto o el nombre seguido de un separador («Me gusta ·
/// Spotify», «Liked Songs (2024)»). Antes valía cualquier nombre que *empezara*
/// por «me gusta», así que playlists como «Me gustas tú» o «Me gusta el rock» se
/// fusionaban con los Me gusta y perdían su nombre.
pub(crate) fn is_liked_collection_name(name: &str) -> bool {
    const NAMES: [&str; 7] = [
        "liked songs",
        "liked music",
        "liked",
        "me gusta",
        "tus me gusta",
        "canciones que te gustan",
        "musica que te gusta",
    ];
    let folded = paths::fold_text(name).replace('_', " ");
    let folded = folded.split_whitespace().collect::<Vec<_>>().join(" ");
    NAMES.iter().any(|base| match folded.strip_prefix(base) {
        Some("") => true,
        Some(rest) => rest
            .trim_start()
            .starts_with(['·', '-', '–', '—', '(', '[', '|', ':', '/']),
        None => false,
    })
}

fn collect_exportify_candidates(
    folder: &Path,
    depth: usize,
    out: &mut Vec<(u64, u64, std::path::PathBuf)>,
) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut subdirs: Vec<std::path::PathBuf> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if depth == 0 {
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.starts_with('.') && !name.eq_ignore_ascii_case("__MACOSX") {
                    subdirs.push(path);
                }
            }
            continue;
        }
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_PLAYLIST_FILE {
            continue;
        }
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(extension.as_str(), "csv" | "zip") {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        out.push((modified, meta.len(), path));
    }
    if depth == 0 {
        for dir in subdirs.into_iter().take(16) {
            collect_exportify_candidates(&dir, 1, out);
        }
    }
}

/// Busca en una carpeta (normalmente Descargas, incluyendo subcarpetas de
/// primer nivel por si se descomprimió el ZIP) y opcionalmente en el buzón interno
/// de Exportify los CSV y ZIP más recientes. Cada archivo solo se analiza una vez
/// mientras no cambie.
pub fn find_exportify_downloads_with_inbox(
    folder: &Path,
    inbox: Option<&Path>,
    custom_folder: bool,
) -> ExportifyDownloads {
    const MAX_CANDIDATES: usize = 60;
    const MAX_RESULTS: usize = 12;
    let mut out = ExportifyDownloads {
        folder: folder.to_string_lossy().to_string(),
        custom_folder,
        files: Vec::new(),
    };
    let mut candidates: Vec<(u64, u64, std::path::PathBuf)> = Vec::new();
    if let Some(inbox_dir) = inbox.filter(|p| p.is_dir()) {
        collect_exportify_candidates(inbox_dir, 0, &mut candidates);
    }
    if folder.is_dir() && inbox.map(|p| p != folder).unwrap_or(true) {
        collect_exportify_candidates(folder, 0, &mut candidates);
    }
    if candidates.is_empty() {
        return out;
    }
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut seen_paths = std::collections::HashSet::new();
    candidates.retain(|(_, _, p)| seen_paths.insert(p.clone()));
    candidates.truncate(MAX_CANDIDATES);

    let mut guard = DOWNLOAD_CACHE.lock();
    let cache = guard.get_or_insert_with(HashMap::new);
    cache.retain(|path, _| candidates.iter().any(|(_, _, candidate)| candidate == path));
    for (modified, size, path) in candidates {
        let meta = match cache.get(&path) {
            Some((m, s, meta)) if *m == modified && *s == size => meta.clone(),
            _ => {
                let meta = if is_exportify_file(&path) {
                    parse_file(&path).ok().map(|bundle| {
                        let tracks: usize = bundle.playlists.iter().map(|p| p.tracks.len()).sum();
                        let kind = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("csv")
                            .to_ascii_lowercase();
                        let has_liked = bundle
                            .playlists
                            .iter()
                            .any(|p| p.source_id == "liked" || is_liked_collection_name(&p.name));
                        let playlist_names = bundle
                            .playlists
                            .iter()
                            .take(4)
                            .map(|p| p.name.clone())
                            .collect();
                        ExportifyMeta {
                            playlists: bundle.playlists.len() as u32,
                            tracks: tracks as u32,
                            kind,
                            playlist_names,
                            has_liked,
                        }
                    })
                } else {
                    None
                };
                cache.insert(path.clone(), (modified, size, meta.clone()));
                meta
            }
        };
        let Some(meta) = meta else {
            continue;
        };
        out.files.push(ExportifyDownload {
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default(),
            path: path.to_string_lossy().to_string(),
            modified,
            size,
            playlists: meta.playlists,
            tracks: meta.tracks,
            kind: meta.kind,
            playlist_names: meta.playlist_names,
            has_liked: meta.has_liked,
        });
        if out.files.len() >= MAX_RESULTS {
            break;
        }
    }
    out
}

fn parse_zip(path: &Path) -> Result<ImportBundle, String> {
    let file = fs::File::open(path).map_err(|error| format!("No se pudo abrir el ZIP: {error}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("ZIP no válido: {error}"))?;
    let mut bundle = ImportBundle {
        origin: path.to_string_lossy().to_string(),
        ..Default::default()
    };
    for index in 0..archive.len() {
        let entry = match archive.by_index(index) {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        if entry.is_dir() {
            continue;
        }
        let entry_name = entry.name().to_string();
        if entry_name.contains("__MACOSX") || entry_name.starts_with('.') {
            continue;
        }
        let ext = Path::new(&entry_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "csv" | "json" | "txt" | "m3u" | "m3u8" | "tsv"
        ) {
            continue;
        }
        if entry.size() > 64 * 1024 * 1024 {
            bundle
                .warnings
                .push(format!("Se omitió {entry_name}: es demasiado grande."));
            continue;
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        if entry
            .take(64 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        let content = String::from_utf8_lossy(&bytes);
        let default_name = playlist_name_from_stem(
            Path::new(&entry_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Playlist"),
        );
        let mut parsed = match ext.as_str() {
            "json" => parse_json(&content, &default_name, &entry_name),
            "csv" | "tsv" => parse_csv(&content, &default_name, &entry_name),
            _ => parse_text(&content, &default_name),
        };
        if parsed.is_empty() {
            continue;
        }
        for playlist in &mut parsed {
            if playlist.source == "import" {
                playlist.source = detect_source(&content, &entry_name);
            }
        }
        bundle.playlists.append(&mut parsed);
    }
    if bundle.playlists.is_empty() {
        return Err(
            "El ZIP no contiene playlists reconocibles. Busca archivos CSV, JSON o M3U de Exportify, Spotify o YouTube Music."
                .into(),
        );
    }
    Ok(bundle)
}

pub(crate) fn finish(mut bundle: ImportBundle) -> Result<ImportBundle, String> {
    let mut seen_playlists: HashSet<String> = HashSet::new();
    let mut out: Vec<ImportedPlaylist> = Vec::new();
    for mut playlist in bundle.playlists.drain(..) {
        let mut seen_tracks: HashSet<String> = HashSet::new();
        let mut tracks: Vec<ImportedTrack> = Vec::new();
        for mut track in playlist.tracks.drain(..) {
            track.title = track.title.trim().chars().take(240).collect();
            track.artist = track.artist.trim().chars().take(200).collect();
            track.album = track.album.trim().chars().take(200).collect();
            track.uri = crate::youtube::canonical_watch_url(&track.uri)
                .unwrap_or_else(|| track.uri.trim().to_string());
            if track.title.is_empty() {
                if let Some(id) = crate::youtube::video_id(&track.uri) {
                    track.title = format!("Vídeo {id}");
                } else {
                    continue;
                }
            }
            let key = format!(
                "{}|{}",
                track.title.to_lowercase(),
                track.artist.to_lowercase()
            );
            if !seen_tracks.insert(key) {
                continue;
            }
            track.id = format!(
                "import-{:016x}",
                paths::stable_hash(&format!(
                    "{}|{}|{}|{}",
                    playlist.name, track.title, track.artist, track.uri
                ))
            );
            tracks.push(track);
        }
        if tracks.is_empty() {
            continue;
        }
        playlist.name = playlist.name.trim().chars().take(80).collect();
        if playlist.name.is_empty() {
            playlist.name = "Playlist importada".into();
        }
        if playlist.source_id.is_empty() && is_liked_collection_name(&playlist.name) {
            playlist.source_id = "liked".into();
        }
        let mut unique_name = playlist.name.clone();
        let mut counter = 2;
        while !seen_playlists.insert(unique_name.to_lowercase()) {
            unique_name = format!("{} · {}", playlist.name, counter);
            counter += 1;
        }
        playlist.name = unique_name;
        playlist.id = format!(
            "imported-{:016x}",
            paths::stable_hash(&format!("{}|{}", playlist.source, playlist.name))
        );
        if playlist.cover.is_empty() {
            if let Some(cover) = tracks
                .iter()
                .find(|t| !t.cover.is_empty())
                .map(|t| t.cover.clone())
            {
                playlist.cover = cover;
            }
        }
        playlist.tracks = tracks;
        out.push(playlist);
    }
    if out.is_empty() {
        return Err("La importación no contenía canciones con título.".into());
    }
    if bundle.cover.is_empty() {
        if let Some(cover) = out
            .iter()
            .find(|p| !p.cover.is_empty())
            .map(|p| p.cover.clone())
        {
            bundle.cover = cover;
        }
    }
    bundle.playlists = out;
    Ok(bundle)
}

fn detect_source(content: &str, filename: &str) -> String {
    let sample: String = content.chars().take(4000).collect();
    let lower = format!("{} {}", filename.to_lowercase(), sample.to_lowercase());
    if lower.contains("track uri") || lower.contains("spotify") || lower.contains("open.spotify") {
        "spotify".into()
    } else if lower.contains("youtube")
        || lower.contains("video id")
        || lower.contains("music.youtube")
    {
        "youtube".into()
    } else {
        "import".into()
    }
}

fn fold_header(value: &str) -> String {
    let value = value.trim_start_matches('\u{feff}');
    let mut out = String::new();
    let mut last_space = false;
    for ch in value.chars() {
        let folded = match ch {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            other => other,
        };
        if folded.is_ascii_alphanumeric() {
            out.push(folded.to_ascii_lowercase());
            last_space = false;
        } else if folded.is_whitespace() && !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

fn find_column(headers: &[String], aliases: &[&str]) -> Option<usize> {
    find_column_excluding(headers, aliases, &[])
}

fn find_column_excluding(
    headers: &[String],
    aliases: &[&str],
    skip: &[Option<usize>],
) -> Option<usize> {
    let normalized: Vec<String> = headers.iter().map(|h| fold_header(h)).collect();
    let blocked: Vec<usize> = skip.iter().copied().flatten().collect();
    let allowed = |index: usize| !blocked.contains(&index);
    for alias in aliases {
        if let Some(index) = normalized.iter().position(|h| h == *alias) {
            if allowed(index) {
                return Some(index);
            }
        }
    }
    for alias in aliases {
        if alias.len() < 5 {
            continue;
        }
        if let Some(index) = normalized.iter().position(|h| h.contains(alias)) {
            if allowed(index) {
                return Some(index);
            }
        }
    }
    None
}

fn parse_csv(content: &str, default_name: &str, filename: &str) -> Vec<ImportedPlaylist> {
    let clean = content.trim_start_matches('\u{feff}');
    let delimiter = if clean.lines().next().unwrap_or("").matches('\t').count()
        > clean.lines().next().unwrap_or("").matches(',').count()
    {
        b'\t'
    } else {
        b','
    };
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .has_headers(false)
        .delimiter(delimiter)
        .from_reader(clean.as_bytes());
    let records: Vec<Vec<String>> = reader
        .records()
        .filter_map(Result::ok)
        .map(|record| record.iter().map(|s| s.trim().to_string()).collect())
        .filter(|fields: &Vec<String>| fields.iter().any(|f| !f.is_empty()))
        .collect();
    if records.is_empty() {
        return Vec::new();
    }

    let title_aliases = [
        "track name",
        "song title",
        "video title",
        "title",
        "titulo",
        "nombre de la cancion",
        "track",
        "song",
        "cancion",
        "name",
        "titre",
    ];
    let artist_aliases = [
        "artist name(s)",
        "artist name",
        "artist names",
        "artists",
        "artist",
        "artista",
        "artistas",
        "artist(s)",
        "artista(s)",
        "artists names",
        "album artist",
        "channel",
        "channel name",
        "uploader",
    ];
    let album_aliases = ["album name", "album", "album title", "album names"];
    let duration_aliases = [
        "duration (ms)",
        "duration ms",
        "duration_ms",
        "duration",
        "duracion",
        "duration (seconds)",
        "length",
        "time",
    ];
    let playlist_aliases = [
        "playlist name",
        "playlist",
        "lista de reproduccion",
        "nombre de la lista de reproduccion",
        "playlist title",
        "nombre de la lista",
        "playlist names",
    ];
    let uri_aliases = [
        "track uri",
        "spotify track uri",
        "uri",
        "url",
        "video id",
        "video_id",
        "videoid",
        "id",
        "song uri",
    ];

    let cover_aliases = ["album image url", "image url", "cover url", "artwork url"];
    let release_aliases = [
        "album release date",
        "release date",
        "year",
        "fecha de lanzamiento",
    ];
    let genre_aliases = ["genres", "genre", "artist genres", "genero"];
    let track_num_aliases = ["track number", "track no", "numero de pista"];
    let disc_num_aliases = ["disc number", "disc no", "numero de disco"];
    let isrc_aliases = ["isrc"];

    let first = &records[0];
    let cover_idx = find_column(first, &cover_aliases);
    let playlist_idx = find_column(first, &playlist_aliases);
    let uri_idx = find_column_excluding(first, &uri_aliases, &[cover_idx]);
    let title_idx = find_column_excluding(first, &title_aliases, &[playlist_idx, uri_idx]);
    let artist_idx = find_column_excluding(first, &artist_aliases, &[playlist_idx, title_idx]);
    let album_idx = find_column_excluding(first, &album_aliases, &[playlist_idx, title_idx]);
    let duration_idx = find_column(first, &duration_aliases);
    let release_idx = find_column(first, &release_aliases);
    let genre_idx = find_column(first, &genre_aliases);
    let track_num_idx = find_column(first, &track_num_aliases);
    let disc_num_idx = find_column(first, &disc_num_aliases);
    let isrc_idx = find_column(first, &isrc_aliases);
    let has_header =
        title_idx.is_some() || (artist_idx.is_some() && album_idx.is_some()) || uri_idx.is_some();
    let title_idx = title_idx.or(if has_header { None } else { Some(0) });
    let ms_header = first
        .get(duration_idx.unwrap_or(usize::MAX))
        .map(|h| fold_header(h).contains("ms"))
        .unwrap_or(false);
    let data_start = if has_header { 1 } else { 0 };

    let source = detect_source(content, filename);
    let mut groups: Vec<(String, Vec<ImportedTrack>)> = Vec::new();
    let mut group_index: HashMap<String, usize> = HashMap::new();
    for fields in records.iter().skip(data_start) {
        let mut uri = uri_idx
            .and_then(|idx| fields.get(idx))
            .cloned()
            .unwrap_or_default();
        let lower_uri = uri.to_ascii_lowercase();
        if lower_uri.starts_with("spotify:episode:") || lower_uri.starts_with("spotify:show:") {
            continue;
        }
        let mut title = title_idx
            .and_then(|idx| fields.get(idx))
            .cloned()
            .unwrap_or_default();
        if fold_header(&title) == "track name" || fold_header(&title) == "title" {
            continue;
        }
        let mut artist = artist_idx
            .and_then(|idx| fields.get(idx))
            .cloned()
            .unwrap_or_default()
            .replace("; ", ", ");
        let mut album = album_idx
            .and_then(|idx| fields.get(idx))
            .cloned()
            .unwrap_or_default();
        let mut duration = duration_idx
            .and_then(|idx| fields.get(idx))
            .and_then(|value| parse_duration(value, ms_header))
            .unwrap_or(0.0);

        if lower_uri.starts_with("spotify:local:") {
            let parts: Vec<&str> = uri.split(':').collect();
            if parts.len() >= 5 {
                if artist.is_empty() {
                    artist = paths::percent_decode(parts[2])
                        .replace('+', " ")
                        .trim()
                        .to_string();
                }
                if album.is_empty() {
                    album = paths::percent_decode(parts[3])
                        .replace('+', " ")
                        .trim()
                        .to_string();
                }
                if title.is_empty() {
                    title = paths::percent_decode(parts[4])
                        .replace('+', " ")
                        .trim()
                        .to_string();
                }
                if duration <= 0.0 {
                    if let Some(secs) = parts.get(5).and_then(|s| s.parse::<f64>().ok()) {
                        duration = secs;
                    }
                }
            }
        }

        let spotify_uri = if lower_uri.starts_with("spotify:track:")
            || lower_uri.contains("open.spotify.com/track/")
        {
            uri.clone()
        } else {
            String::new()
        };
        if let Some(url) = crate::youtube::canonical_watch_url(&uri) {
            uri = url;
        }
        if title.is_empty() {
            if let Some(id) = crate::youtube::video_id(&uri) {
                title = format!("Vídeo {id}");
            } else {
                continue;
            }
        }
        let group_name = playlist_idx
            .and_then(|idx| fields.get(idx))
            .filter(|name| !name.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| default_name.to_string());
        let cover = cover_idx
            .and_then(|idx| fields.get(idx))
            .filter(|url| url.starts_with("https://"))
            .cloned()
            .unwrap_or_default();
        let year = release_idx
            .and_then(|idx| fields.get(idx))
            .and_then(|raw| raw.trim().get(..4))
            .and_then(|y| y.parse::<u32>().ok())
            .filter(|y| (1900..=2100).contains(y));
        let genre = genre_idx
            .and_then(|idx| fields.get(idx))
            .map(|raw| raw.split(',').next().unwrap_or("").trim().to_string())
            .unwrap_or_default();
        let track_number = track_num_idx
            .and_then(|idx| fields.get(idx))
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .filter(|n| *n > 0);
        let disc_number = disc_num_idx
            .and_then(|idx| fields.get(idx))
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .filter(|n| *n > 0);
        let isrc = isrc_idx
            .and_then(|idx| fields.get(idx))
            .map(|raw| raw.trim().to_string())
            .unwrap_or_default();

        let track = ImportedTrack {
            id: String::new(),
            title,
            artist,
            album,
            duration,
            uri,
            cover,
            year,
            genre,
            track_number,
            disc_number,
            isrc,
            spotify_uri,
        };
        match group_index.get(&group_name) {
            Some(index) => groups[*index].1.push(track),
            None => {
                group_index.insert(group_name.clone(), groups.len());
                groups.push((group_name, vec![track]));
            }
        }
    }

    groups
        .into_iter()
        .map(|(name, tracks)| {
            let source_id = if is_liked_collection_name(&name) {
                "liked".to_string()
            } else {
                String::new()
            };
            ImportedPlaylist {
                id: String::new(),
                name,
                description: String::new(),
                source: source.clone(),
                source_id,
                cover: String::new(),
                partial: false,
                tracks,
            }
        })
        .filter(|playlist| !playlist.tracks.is_empty())
        .collect()
}

fn parse_duration(value: &str, ms_header: bool) -> Option<f64> {
    let raw = value
        .trim()
        .trim_end_matches(" ms")
        .trim_end_matches("ms")
        .trim();
    if raw.is_empty() {
        return None;
    }
    if raw.contains(':') {
        let mut total = 0.0;
        for (index, part) in raw.split(':').rev().enumerate() {
            let number: f64 = part.trim().parse().ok()?;
            total += number * 60f64.powi(index as i32);
        }
        return Some(total);
    }
    let number: f64 = raw.replace(',', ".").parse().ok()?;
    if ms_header || number > 10_000.0 {
        Some(number / 1000.0)
    } else {
        Some(number)
    }
}

fn parse_text(content: &str, default_name: &str) -> Vec<ImportedPlaylist> {
    let mut groups: Vec<(String, Vec<ImportedTrack>)> = Vec::new();
    let mut group_index: HashMap<String, usize> = HashMap::new();
    let mut current_name = default_name.to_string();
    let mut pending_duration = 0.0;
    let mut pending_title: Option<String> = None;

    let push = |groups: &mut Vec<(String, Vec<ImportedTrack>)>,
                group_index: &mut HashMap<String, usize>,
                name: &str,
                track: ImportedTrack| {
        match group_index.get(name) {
            Some(index) => groups[*index].1.push(track),
            None => {
                group_index.insert(name.to_string(), groups.len());
                groups.push((name.to_string(), vec![track]));
            }
        }
    };

    for raw_line in content.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }
        let lower = line.to_lowercase();
        if lower.starts_with("#extinf:") {
            let rest = line["#EXTINF:".len()..].to_string();
            let (duration_text, title) = rest.split_once(',').unwrap_or(("0", &rest));
            // `-1` significa «duración desconocida» en M3U extendido.
            let seconds: f64 = duration_text.trim().parse().unwrap_or(0.0);
            pending_duration = if seconds.is_finite() {
                seconds.max(0.0)
            } else {
                0.0
            };
            pending_title = Some(title.trim().to_string());
            continue;
        }
        if lower.starts_with("#extm3u") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ") {
            current_name = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = line.strip_prefix("# Playlist:") {
            current_name = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = line.strip_prefix("#PL:") {
            current_name = rest.trim().to_string();
            continue;
        }
        if lower.starts_with("#playlist:") {
            let name = line["#PLAYLIST:".len()..].trim();
            if !name.is_empty() {
                current_name = name.to_string();
            }
            continue;
        }
        if line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        if line.starts_with("http://") || line.starts_with("https://") {
            // Una URL suelta suele ser la ruta de una pista M3U ya descrita por #EXTINF.
            if let Some(title) = pending_title.take() {
                let (artist, clean_title) = split_artist_title(&title);
                push(
                    &mut groups,
                    &mut group_index,
                    &current_name,
                    ImportedTrack {
                        id: String::new(),
                        title: clean_title,
                        artist,
                        duration: pending_duration,
                        uri: line.to_string(),
                        ..Default::default()
                    },
                );
                pending_duration = 0.0;
            }
            continue;
        }

        if let Some(title) = pending_title.take() {
            let (artist, clean_title) = split_artist_title(&title);
            push(
                &mut groups,
                &mut group_index,
                &current_name,
                ImportedTrack {
                    id: String::new(),
                    title: clean_title,
                    artist,
                    duration: pending_duration,
                    ..Default::default()
                },
            );
            pending_duration = 0.0;
            continue;
        }

        let cleaned = strip_track_number(line);
        let (title, artist, album) = split_imported_line(cleaned);
        if title.trim().is_empty() {
            pending_duration = 0.0;
            continue;
        }
        push(
            &mut groups,
            &mut group_index,
            &current_name,
            ImportedTrack {
                id: String::new(),
                title: title.trim().to_string(),
                artist: artist.trim().to_string(),
                album: album.trim().to_string(),
                duration: pending_duration.max(0.0),
                uri: String::new(),
                cover: String::new(),
                ..Default::default()
            },
        );
        pending_duration = 0.0;
    }
    let source = detect_source(content, default_name);
    groups
        .into_iter()
        .map(|(name, tracks)| ImportedPlaylist {
            id: String::new(),
            name,
            description: String::new(),
            source: source.clone(),
            tracks,
            ..Default::default()
        })
        .filter(|playlist| !playlist.tracks.is_empty())
        .collect()
}

fn strip_track_number(value: &str) -> &str {
    let trimmed = value.trim_start();
    let mut chars = trimmed.char_indices();
    let mut digits = 0usize;
    let mut end = 0usize;
    for (index, ch) in chars.by_ref() {
        if ch.is_ascii_digit() && digits < 4 {
            digits += 1;
            end = index + ch.len_utf8();
        } else {
            break;
        }
    }
    if digits == 0 {
        return trimmed;
    }
    let rest = trimmed[end..].trim_start();
    if let Some(after) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')')) {
        if after.chars().next().is_some_and(char::is_whitespace) {
            return after.trim_start();
        }
    }
    trimmed
}

/// Acepta las formas que sugiere el importador:
/// «Artista - Título», «Título · Artista» y columnas separadas por tabulaciones.
fn split_imported_line(value: &str) -> (String, String, String) {
    let line = value.trim();
    for separator in [" · ", " • ", " | "] {
        if let Some((left, right)) = line.split_once(separator) {
            return (
                left.trim().to_string(),
                right.trim().to_string(),
                String::new(),
            );
        }
    }
    for separator in [" – ", " — ", " - "] {
        if let Some((left, right)) = line.split_once(separator) {
            return (
                right.trim().to_string(),
                left.trim().to_string(),
                String::new(),
            );
        }
    }
    if line.contains('\t') {
        let parts: Vec<&str> = line
            .split('\t')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() >= 2 {
            return (
                parts[0].to_string(),
                parts[1].to_string(),
                parts.get(2).copied().unwrap_or_default().to_string(),
            );
        }
    }
    (line.to_string(), String::new(), String::new())
}

fn split_artist_title(value: &str) -> (String, String) {
    if let Some((artist, title)) = value.split_once(" - ") {
        (artist.trim().to_string(), title.trim().to_string())
    } else {
        (String::new(), value.trim().to_string())
    }
}

fn parse_json(content: &str, default_name: &str, filename: &str) -> Vec<ImportedPlaylist> {
    let Ok(value) = serde_json::from_str::<Value>(content) else {
        return parse_text(content, default_name);
    };
    let mut playlists = Vec::new();
    collect_json_playlists(&value, default_name, &mut playlists);
    if playlists.is_empty() {
        if let Some(tracks) = json_track_list(&value) {
            playlists.push(ImportedPlaylist {
                id: String::new(),
                name: default_name.to_string(),
                description: String::new(),
                source: detect_source(content, filename),
                tracks,
                ..Default::default()
            });
        }
    }
    playlists
}

fn collect_json_playlists(value: &Value, default_name: &str, out: &mut Vec<ImportedPlaylist>) {
    match value {
        Value::Array(items) => {
            if items
                .iter()
                .any(|item| playlist_object_name(item).is_some())
            {
                for item in items {
                    if let Some(playlist) = parse_json_playlist(item, default_name) {
                        out.push(playlist);
                    }
                }
            } else if let Some(tracks) = json_track_list(value) {
                if !tracks.is_empty() {
                    out.push(ImportedPlaylist {
                        id: String::new(),
                        name: default_name.to_string(),
                        description: String::new(),
                        source: "import".into(),
                        tracks,
                        ..Default::default()
                    });
                }
            }
        }
        Value::Object(map) => {
            for key in ["playlists", "Playlists", "playlist"] {
                if let Some(child) = map.get(key) {
                    collect_json_playlists(child, default_name, out);
                }
            }
            if out.is_empty() {
                if let Some(playlist) = parse_json_playlist(value, default_name) {
                    out.push(playlist);
                } else if let Some(tracks) = json_track_list(value) {
                    if !tracks.is_empty() {
                        out.push(ImportedPlaylist {
                            id: String::new(),
                            name: default_name.to_string(),
                            description: String::new(),
                            source: "import".into(),
                            tracks,
                            ..Default::default()
                        });
                    }
                }
            }
        }
        _ => {}
    }
}

fn playlist_object_name(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    if object.contains_key("tracks") || object.contains_key("items") || object.contains_key("songs")
    {
        for key in ["name", "title", "playlistName", "playlist_name"] {
            if let Some(name) = object.get(key).and_then(Value::as_str) {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn parse_json_playlist(value: &Value, default_name: &str) -> Option<ImportedPlaylist> {
    let object = value.as_object()?;
    let tracks_value = ["tracks", "items", "songs"]
        .iter()
        .find_map(|key| object.get(*key))?;
    let name = ["name", "title", "playlistName", "playlist_name"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .unwrap_or(default_name)
        .to_string();
    let description = ["description", "desc", "subtitle"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let tracks = json_track_list(tracks_value)?;
    if tracks.is_empty() {
        return None;
    }
    Some(ImportedPlaylist {
        id: String::new(),
        name,
        description,
        source: "import".into(),
        tracks,
        ..Default::default()
    })
}

fn json_track_list(value: &Value) -> Option<Vec<ImportedTrack>> {
    let items = value.as_array()?;
    let mut tracks = Vec::new();
    for item in items {
        let object = item.get("track").unwrap_or(item);
        if object.is_null() {
            continue;
        }
        let title = json_string(
            object,
            &[
                "trackName",
                "track_name",
                "title",
                "name",
                "songTitle",
                "song",
                "label",
            ],
        );
        let Some(title) = title else {
            continue;
        };
        if title.trim().is_empty() {
            continue;
        }
        let artist = json_artist(object);
        let album = json_string(
            object,
            &[
                "albumName",
                "album_name",
                "album",
                "albumTitle",
                "release_name",
            ],
        )
        .unwrap_or_default();
        let duration_raw = json_number(
            object,
            &[
                "duration_ms",
                "durationMs",
                "duration",
                "length",
                "lengthMs",
                "trackDuration",
            ],
        )
        .unwrap_or(0.0);
        let duration = if duration_raw > 10_000.0 {
            duration_raw / 1000.0
        } else {
            duration_raw
        };
        let uri = json_string(
            object,
            &[
                "trackUri",
                "track_uri",
                "uri",
                "url",
                "webpage_url",
                "videoId",
                "id",
            ],
        )
        .unwrap_or_default();
        let cover = json_string(object, &["cover", "image", "thumbnail", "albumImageUrl"])
            .filter(|url| url.starts_with("https://"))
            .unwrap_or_default();
        let spotify_uri = if uri.to_ascii_lowercase().starts_with("spotify:track:")
            || uri.to_ascii_lowercase().contains("open.spotify.com/track/")
        {
            uri.clone()
        } else {
            String::new()
        };
        tracks.push(ImportedTrack {
            id: String::new(),
            title,
            artist,
            album,
            duration,
            uri,
            cover,
            spotify_uri,
            ..Default::default()
        });
    }
    Some(tracks)
}

fn json_string(value: &Value, keys: &[&str]) -> Option<String> {
    let object = value.as_object()?;
    for key in keys {
        if let Some(text) = object.get(*key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return Some(text.trim().to_string());
            }
        }
        if let Some(number) = object.get(*key).and_then(Value::as_f64) {
            return Some(number.to_string());
        }
    }
    None
}

fn json_number(value: &Value, keys: &[&str]) -> Option<f64> {
    let object = value.as_object()?;
    for key in keys {
        if let Some(number) = object.get(*key).and_then(Value::as_f64) {
            return Some(number);
        }
        if let Some(text) = object.get(*key).and_then(Value::as_str) {
            if let Some(number) = parse_duration(text, false) {
                return Some(number);
            }
        }
    }
    None
}

fn json_artist(value: &Value) -> String {
    let object = match value.as_object() {
        Some(object) => object,
        None => return String::new(),
    };
    for key in [
        "artistName",
        "artist_name",
        "artist",
        "artists",
        "subtitle",
        "albumArtist",
    ] {
        let Some(artist) = object.get(key) else {
            continue;
        };
        if let Some(text) = artist.as_str() {
            if !text.trim().is_empty() {
                return text.trim().to_string();
            }
        }
        if let Some(array) = artist.as_array() {
            let names: Vec<String> = array
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .map(str::to_string)
                        .or_else(|| item.get("name").and_then(Value::as_str).map(str::to_string))
                })
                .filter(|name| !name.trim().is_empty())
                .collect();
            if !names.is_empty() {
                return names.join(", ");
            }
        }
    }
    String::new()
}

// ---------- Spotify (enlace público) ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpotifyResource {
    Playlist(String),
    Album(String),
    Track(String),
}

impl SpotifyResource {
    fn kind(&self) -> &'static str {
        match self {
            Self::Playlist(_) => "playlist",
            Self::Album(_) => "album",
            Self::Track(_) => "track",
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Playlist(id) | Self::Album(id) | Self::Track(id) => id,
        }
    }
}

pub fn resolve_spotify_short_url(url: &str) -> String {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.contains("spotify.link/") || lower.contains("spotify.app.link/")) {
        return trimmed.to_string();
    }
    let Ok(client) = crate::net::browser_client() else {
        return trimmed.to_string();
    };
    client
        .get(trimmed)
        .send()
        .map(|resp| resp.url().to_string())
        .unwrap_or_else(|_| trimmed.to_string())
}

pub fn spotify_from_url(url: &str) -> Result<ImportBundle, String> {
    let resolved = resolve_spotify_short_url(url);
    let resource = extract_spotify_resource(&resolved).ok_or_else(|| {
        "No reconozco ese enlace de Spotify. Pega una playlist, un álbum o una canción.".to_string()
    })?;
    let playlist = spotify_public_resource(&resource)?;
    let visible = playlist.tracks.len();
    let warning = match &resource {
        SpotifyResource::Playlist(_) => format!(
            "Spotify muestra {visible} pistas en su reproductor público. Si la playlist tiene más, conecta tu cuenta o importa su ZIP de Exportify."
        ),
        SpotifyResource::Album(_) => format!(
            "Álbum leído desde la vista pública de Spotify ({visible} pistas). Si falta alguna pista en álbumes largos, usa Exportify."
        ),
        SpotifyResource::Track(_) => {
            "Canción leída desde el enlace de Spotify. Al reproducirla se buscará en YouTube."
                .to_string()
        }
    };
    let cover = playlist.cover.clone();
    let bundle = ImportBundle {
        playlists: vec![playlist],
        warnings: vec![warning],
        origin: format!(
            "https://open.spotify.com/{}/{}",
            resource.kind(),
            resource.id()
        ),
        cover,
    };
    finish(bundle)
}

/// Lee lo que el reproductor público incrustable de Spotify enseña de una
/// playlist: sin sesión, pero limitado a las primeras pistas y sin álbum.
pub(crate) fn spotify_public_playlist(id: &str) -> Result<ImportedPlaylist, String> {
    spotify_public_resource(&SpotifyResource::Playlist(id.to_string()))
}

fn spotify_public_resource(resource: &SpotifyResource) -> Result<ImportedPlaylist, String> {
    let kind = resource.kind();
    let id = resource.id();
    let embed = format!("https://open.spotify.com/embed/{kind}/{id}");
    let client = crate::net::browser_client()
        .map_err(|error| format!("No se pudo preparar la consulta a Spotify: {error}"))?;
    let response = client
        .get(&embed)
        .send()
        .map_err(|error| format!("No se pudo consultar Spotify: {error}"))?;
    if !response.status().is_success() {
        return Err("Spotify no respondió. Comprueba el enlace o usa un ZIP de Exportify.".into());
    }
    let html = response
        .text()
        .map_err(|error| format!("No se pudo leer la respuesta de Spotify: {error}"))?;
    let mut playlist = parse_spotify_embed(&html)?;
    playlist.source_id = id.to_string();
    if matches!(resource, SpotifyResource::Playlist(_)) && playlist.tracks.len() >= 95 {
        playlist.partial = true;
    }
    Ok(playlist)
}

fn embed_cover_url(entity: &Value) -> String {
    let candidates = [
        entity.pointer("/coverArt/sources/0/url"),
        entity.pointer("/coverArt/sources/1/url"),
        entity.pointer("/visualIdentity/image/0/url"),
        entity.pointer("/images/0/url"),
    ];
    for candidate in candidates {
        if let Some(url) = candidate
            .and_then(Value::as_str)
            .filter(|url| url.starts_with("https://"))
        {
            return url.to_string();
        }
    }
    String::new()
}

fn parse_spotify_embed(html: &str) -> Result<ImportedPlaylist, String> {
    if html.len() < 1000 {
        return Err("Spotify devolvió una página vacía. Prueba con un ZIP exportado.".into());
    }
    let marker = "id=\"__NEXT_DATA__\" type=\"application/json\">";
    let start = html
        .find(marker)
        .map(|index| index + marker.len())
        .ok_or_else(|| "Spotify no devolvió datos legibles para este enlace.".to_string())?;
    let end = html[start..]
        .find("</script>")
        .map(|index| start + index)
        .ok_or_else(|| "La respuesta de Spotify está incompleta.".to_string())?;
    let data: Value = serde_json::from_str(&html[start..end])
        .map_err(|_| "No se pudo interpretar la respuesta pública de Spotify.".to_string())?;

    let entity = find_key(&data, "entity").unwrap_or(&data);
    let cover = embed_cover_url(entity);
    let name = ["name", "title"]
        .iter()
        .find_map(|key| entity.get(*key).and_then(Value::as_str))
        .unwrap_or("Playlist de Spotify")
        .to_string();
    let entity_type = entity
        .get("type")
        .or_else(|| entity.get("entityType"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let mut tracks = Vec::new();
    if let Some(track_list) = find_key(entity, "trackList").and_then(Value::as_array) {
        let album_fallback = if entity_type == "album" {
            name.clone()
        } else {
            String::new()
        };
        for item in track_list {
            if item.get("entityType").and_then(Value::as_str) == Some("episode") {
                continue;
            }
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() {
                continue;
            }
            let artist = item
                .get("subtitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                // El reproductor separa los artistas con espacios duros.
                .replace('\u{a0}', " ")
                .trim()
                .to_string();
            let duration_ms = item.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
            let uri = item
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let spotify_uri = uri.clone();
            tracks.push(ImportedTrack {
                id: String::new(),
                title,
                artist,
                album: album_fallback.clone(),
                duration: duration_ms / 1000.0,
                uri,
                cover: if entity_type == "album" {
                    cover.clone()
                } else {
                    String::new()
                },
                spotify_uri,
                ..Default::default()
            });
        }
    } else if entity_type == "track" {
        let title = name.trim().to_string();
        let artist = entity
            .get("artists")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|a| a.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .or_else(|| {
                entity
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .map(|s| s.replace('\u{a0}', " "))
            })
            .unwrap_or_default()
            .trim()
            .to_string();
        let duration_ms = entity
            .get("duration")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let uri = entity
            .get("uri")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !title.is_empty() {
            tracks.push(ImportedTrack {
                id: String::new(),
                title,
                artist,
                album: String::new(),
                duration: duration_ms / 1000.0,
                spotify_uri: uri.clone(),
                uri,
                cover: cover.clone(),
                ..Default::default()
            });
        }
    } else {
        return Err(
            "Spotify no muestra las pistas de este enlace. Exporta el ZIP con Exportify.".into(),
        );
    }
    if tracks.is_empty() {
        return Err(
            "Spotify no ofrece las pistas de esta playlist sin iniciar sesión. Usa Exportify o el ZIP de tus datos."
                .into(),
        );
    }
    Ok(ImportedPlaylist {
        id: String::new(),
        name,
        description: "Importada desde un enlace público de Spotify.".into(),
        source: "spotify".into(),
        source_id: String::new(),
        cover,
        partial: false,
        tracks,
    })
}

pub(crate) fn extract_spotify_resource(url: &str) -> Option<SpotifyResource> {
    let trimmed = url.trim();
    for (prefix, ctor) in [
        (
            "spotify:playlist:",
            SpotifyResource::Playlist as fn(String) -> SpotifyResource,
        ),
        (
            "spotify:album:",
            SpotifyResource::Album as fn(String) -> SpotifyResource,
        ),
        (
            "spotify:track:",
            SpotifyResource::Track as fn(String) -> SpotifyResource,
        ),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let id: String = rest
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric())
                .collect();
            if id.len() >= 10 {
                return Some(ctor(id));
            }
        }
    }
    for (marker, ctor) in [
        (
            "/playlist/",
            SpotifyResource::Playlist as fn(String) -> SpotifyResource,
        ),
        (
            "/album/",
            SpotifyResource::Album as fn(String) -> SpotifyResource,
        ),
        (
            "/track/",
            SpotifyResource::Track as fn(String) -> SpotifyResource,
        ),
    ] {
        if let Some(pos) = trimmed.find(marker) {
            let index = pos + marker.len();
            let id: String = trimmed[index..]
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric())
                .collect();
            if id.len() >= 10 {
                return Some(ctor(id));
            }
        }
    }
    None
}

#[allow(dead_code)]
pub(crate) fn extract_spotify_playlist_id(url: &str) -> Option<String> {
    match extract_spotify_resource(url) {
        Some(SpotifyResource::Playlist(id)) => Some(id),
        _ => None,
    }
}

fn find_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(found) = value.get(key) {
        return Some(found);
    }
    match value {
        Value::Object(map) => map.values().find_map(|child| find_key(child, key)),
        Value::Array(items) => items.iter().find_map(|child| find_key(child, key)),
        _ => None,
    }
}

/// Importa una playlist de YouTube / YouTube Music sin descargar nada todavía.
pub fn youtube_from_url(paths: &crate::paths::Paths, url: &str) -> Result<ImportBundle, String> {
    let (name, tracks) = crate::youtube::fetch_flat_playlist(paths, url)?;
    let bundle = ImportBundle {
        playlists: vec![ImportedPlaylist {
            id: String::new(),
            name,
            description: "Importada desde YouTube Music. Las coincidencias ya son directas.".into(),
            source: "youtube".into(),
            tracks,
            ..Default::default()
        }],
        warnings: vec![
            "Las pistas de YouTube se descargan del vídeo original que indica la playlist.".into(),
        ],
        origin: url.to_string(),
        ..Default::default()
    };
    finish(bundle)
}

pub fn parse_text_pasted(text: &str, name: &str) -> Result<ImportBundle, String> {
    let bundle = ImportBundle {
        playlists: parse_text(text, name),
        origin: "Texto pegado".into(),
        ..Default::default()
    };
    finish(bundle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m3u8_export_lists_local_files_and_youtube_links() {
        // Ruta absoluta de cada sistema: en Windows `/home/…` no lo es.
        let local = if cfg!(windows) {
            r"C:\Users\ana\Música\Lúa - Bajamar.flac"
        } else {
            "/home/ana/Música/Lúa - Bajamar.flac"
        };
        let playlist = ExportPlaylist {
            name: "Viaje\nnocturno".into(),
            tracks: vec![
                ExportTrack {
                    title: "Bajamar".into(),
                    artist: "Lúa".into(),
                    duration: 88.4,
                    path: local.into(),
                    ..Default::default()
                },
                ExportTrack {
                    title: "Cromo\r\n(versión)".into(),
                    artist: "Vera Nox".into(),
                    duration: 0.0,
                    uri: "https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=RD".into(),
                    ..Default::default()
                },
                ExportTrack {
                    title: "Solo Spotify".into(),
                    artist: "Nadie".into(),
                    uri: "spotify:track:4iV5W9uYEdYUVa79Axb7Rh".into(),
                    ..Default::default()
                },
            ],
        };
        let (text, written) = m3u8_text(&playlist);
        assert_eq!(written, 2);
        assert_eq!(
            text,
            format!(
                "#EXTM3U\n#PLAYLIST:Viaje nocturno\n\
                 #EXTINF:88,Lúa - Bajamar\n{local}\n\
                 #EXTINF:-1,Vera Nox - Cromo (versión)\nhttps://www.youtube.com/watch?v=dQw4w9WgXcQ\n"
            )
        );
        // El propio importador la vuelve a leer igual.
        let imported = parse_text(&text, "Por defecto");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].name, "Viaje nocturno");
        let tracks = &imported[0].tracks;
        assert_eq!(tracks.len(), 2);
        assert_eq!(
            (tracks[0].artist.as_str(), tracks[0].title.as_str()),
            ("Lúa", "Bajamar")
        );
        assert!((tracks[0].duration - 88.0).abs() < f64::EPSILON);
        assert_eq!(tracks[1].uri, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(tracks[1].duration, 0.0, "-1 es duración desconocida");
    }

    #[test]
    fn m3u8_export_refuses_playlists_without_playable_entries() {
        let playlist = ExportPlaylist {
            name: "Solo metadatos".into(),
            tracks: vec![ExportTrack {
                title: "Canción".into(),
                uri: "https://open.spotify.com/track/4iV5W9uYEdYUVa79Axb7Rh".into(),
                ..Default::default()
            }],
        };
        let target = std::env::temp_dir().join(format!(
            "davusic-m3u8-{}-{}.m3u8",
            std::process::id(),
            paths::stable_hash("vacía")
        ));
        assert!(save_m3u8(&target, &playlist).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn liked_collections_need_the_exact_name() {
        for liked in [
            "Liked Songs",
            "liked_songs",
            "Me gusta",
            "Me Gusta · Spotify",
            "Liked Songs (2024)",
            "Canciones que te gustan",
            "Música que te gusta",
        ] {
            assert!(is_liked_collection_name(liked), "{liked}");
        }
        for playlist in [
            "Me gustas tú",
            "Me gusta el rock",
            "Me gusta bailar - 2023",
            "Likedin",
            "Songs I liked",
        ] {
            assert!(!is_liked_collection_name(playlist), "{playlist}");
        }
    }

    #[test]
    fn pasted_lists_accept_artist_title_and_title_dot_artist() {
        let bundle = parse_text_pasted(
            "Lúa - Bajamar\n1. Sal y miel · Lúa\n# comentario\n03) Vera Nox — Cromo\n",
            "Lista de prueba",
        )
        .expect("la lista debería ser válida");
        assert_eq!(bundle.playlists.len(), 1);
        let tracks = &bundle.playlists[0].tracks;
        assert_eq!(tracks.len(), 3);
        assert_eq!(
            (tracks[0].artist.as_str(), tracks[0].title.as_str()),
            ("Lúa", "Bajamar")
        );
        assert_eq!(
            (tracks[1].artist.as_str(), tracks[1].title.as_str()),
            ("Lúa", "Sal y miel")
        );
        assert_eq!(
            (tracks[2].artist.as_str(), tracks[2].title.as_str()),
            ("Vera Nox", "Cromo")
        );
    }

    #[test]
    fn m3u_extinf_uses_artist_first_and_keeps_duration() {
        let bundle = parse_text_pasted(
            "#EXTM3U\n#EXTINF:88,Lúa - Bajamar\nhttps://example.test/bajamar.mp3\n",
            "M3U",
        )
        .expect("el M3U debería ser válido");
        let track = &bundle.playlists[0].tracks[0];
        assert_eq!(track.title, "Bajamar");
        assert_eq!(track.artist, "Lúa");
        assert_eq!(track.duration, 88.0);
        assert_eq!(track.uri, "https://example.test/bajamar.mp3");
    }

    #[test]
    fn csv_groups_youtube_takeout_playlists() {
        let content =
            "Playlist Name,Track Name,Artist Name,Album Name,Track Duration (ms),Video ID\n\
Noche,Vía 88,Nocturno 88,Autopista,78000,dQw4w9WgXcQ\n\
Noche,Cromo,Vera Nox,Neón,64000,aaaaaaaaaaa\n\
Día,Bajamar,Lúa,Mareas,88000,bbbbbbbbbbb\n";
        let playlists = parse_csv(content, "Takeout", "playlist.csv");
        assert_eq!(playlists.len(), 2);
        let night = playlists
            .iter()
            .find(|playlist| playlist.name == "Noche")
            .unwrap();
        assert_eq!(night.tracks.len(), 2);
        assert_eq!(night.tracks[0].duration, 78.0);
        assert_eq!(night.source, "youtube");
        assert_eq!(
            night.tracks[0].uri,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
    }

    #[test]
    fn takeout_video_id_without_title_still_imports() {
        let content = "Playlist Title,Video ID,Channel\n\
Noche,dQw4w9WgXcQ,Nocturno 88\n";
        let playlists = parse_csv(content, "Takeout", "watch-later.csv");
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].name, "Noche");
        assert_eq!(playlists[0].tracks[0].artist, "Nocturno 88");
        assert!(playlists[0].tracks[0].uri.contains("dQw4w9WgXcQ"));
    }

    #[test]
    fn zip_bundles_multiple_exportify_files() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("davusic-zip-test-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("exportify.zip");
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        zip.start_file("Exportify/Noche.csv", options).unwrap();
        zip.write_all(
            b"Track Name,Artist Name(s),Album Name,Track URI\n\
Via 88,Nocturno 88,Autopista,spotify:track:via\n\
Cromo,Vera Nox,Neon,spotify:track:cromo\n",
        )
        .unwrap();
        zip.start_file("Exportify/Dia.csv", options).unwrap();
        zip.write_all(
            b"Track Name,Artist Name(s),Album Name\n\
Bajamar,Lua,Mareas\n",
        )
        .unwrap();
        zip.finish().unwrap();

        let bundle = parse_file(&path).expect("el ZIP debería leerse");
        assert_eq!(bundle.playlists.len(), 2);
        let night = bundle
            .playlists
            .iter()
            .find(|playlist| playlist.name == "Noche")
            .unwrap();
        assert_eq!(night.tracks.len(), 2);
        assert_eq!(night.source, "spotify");
        assert_eq!(night.tracks[0].title, "Via 88");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exportify_csv_reads_spotify_fields() {
        let content = "Track Name,Artist Name(s),Album Name,Track URI\n\
Bajamar,Lúa,Mareas,spotify:track:abc\n\
Sal y miel,\"Lúa, Berta\",Mareas,spotify:track:def\n";
        let playlists = parse_csv(content, "Exportify", "Exportify.csv");
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].tracks.len(), 2);
        assert_eq!(playlists[0].tracks[1].artist, "Lúa, Berta");
        assert_eq!(playlists[0].source, "spotify");
    }

    #[test]
    fn exported_exportify_zip_can_be_imported_again() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "davusic-export-test-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("davusic-exportify.zip");
        let playlist = ExportPlaylist {
            name: "Noche".into(),
            tracks: vec![
                ExportTrack {
                    title: "Vía 88".into(),
                    artist: "Nocturno 88".into(),
                    album: "Autopista".into(),
                    duration: 78.0,
                    uri: "spotify:track:via".into(),
                    ..Default::default()
                },
                ExportTrack {
                    title: "Sal y miel".into(),
                    artist: "Lúa, Berta".into(),
                    album: "Mareas".into(),
                    duration: 64.5,
                    uri: "spotify:track:miel".into(),
                    ..Default::default()
                },
            ],
        };
        save_exportify_zip(&path, &[playlist]).expect("el ZIP debería escribirse");

        let bundle = parse_file(&path).expect("el ZIP debería importarse");
        assert_eq!(bundle.playlists.len(), 1);
        assert_eq!(bundle.playlists[0].name, "Noche");
        assert_eq!(bundle.playlists[0].tracks.len(), 2);
        assert_eq!(bundle.playlists[0].tracks[0].title, "Vía 88");
        assert_eq!(bundle.playlists[0].tracks[1].artist, "Lúa, Berta");
        assert_eq!(bundle.playlists[0].tracks[1].duration, 64.5);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exported_exportify_csv_can_be_imported_again() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "davusic-csv-export-test-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("Noche.csv");
        let playlist = ExportPlaylist {
            name: "Noche".into(),
            tracks: vec![ExportTrack {
                title: "Via 88".into(),
                artist: "Nocturno 88".into(),
                album: "Autopista".into(),
                duration: 78.0,
                uri: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                ..Default::default()
            }],
        };
        save_exportify_csv(&path, &playlist).expect("el CSV debería escribirse");

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("Track Name,Artist Name(s),Album Name"));
        assert!(text.contains("Noche"));
        assert!(text.contains("78000"));

        let bundle = parse_file(&path).expect("el CSV debería importarse");
        assert_eq!(bundle.playlists.len(), 1);
        assert_eq!(bundle.playlists[0].name, "Noche");
        assert_eq!(bundle.playlists[0].tracks[0].title, "Via 88");
        assert_eq!(bundle.playlists[0].tracks[0].duration, 78.0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exportify_csv_keeps_album_art_and_real_uri() {
        let content =
            "Track URI,Track Name,Album Name,Artist Name(s),Album Image URL,Duration (ms)\n\
spotify:track:abc,Bajamar,Mareas,Lúa,https://i.scdn.co/image/abc,88000\n";
        let playlists = parse_csv(content, "Exportify", "Exportify.csv");
        let track = &playlists[0].tracks[0];
        assert_eq!(track.uri, "spotify:track:abc");
        assert_eq!(track.cover, "https://i.scdn.co/image/abc");
        assert_eq!(track.duration, 88.0);
    }

    #[test]
    fn public_embed_page_is_parsed() {
        let data = serde_json::json!({"props": {"pageProps": {"state": {"data": {"entity": {
            "name": "Noche",
            "trackList": [
                {"uri": "spotify:track:via", "title": "Vía 88", "subtitle": "Nocturno 88,\u{a0}Lúa",
                 "duration": 78000, "entityType": "track"},
                {"uri": "spotify:episode:x", "title": "Un episodio", "subtitle": "Podcast",
                 "duration": 1000, "entityType": "episode"}
            ]
        }}}}}});
        let html = format!(
            "<html>{}<script id=\"__NEXT_DATA__\" type=\"application/json\">{data}</script></html>",
            " ".repeat(1200)
        );
        let playlist = parse_spotify_embed(&html).expect("la página debería leerse");
        assert_eq!(playlist.name, "Noche");
        assert_eq!(playlist.tracks.len(), 1);
        assert_eq!(playlist.tracks[0].artist, "Nocturno 88, Lúa");
        assert_eq!(playlist.tracks[0].duration, 78.0);
    }

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("davusic-{tag}-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    const EXPORTIFY_CSV: &str = "\"Track URI\",\"Track Name\",\"Artist URI(s)\",\"Artist Name(s)\",\"Album URI\",\"Album Name\",\"Album Artist URI(s)\",\"Album Artist Name(s)\",\"Album Release Date\",\"Album Image URL\",\"Disc Number\",\"Track Number\",\"Track Duration (ms)\",\"Track Preview URL\",\"Explicit\",\"Popularity\",\"ISRC\",\"Added By\",\"Added At\"\n\
\"spotify:track:via\",\"Vía 88\",\"spotify:artist:n88\",\"Nocturno 88, Lúa\",\"spotify:album:aut\",\"Autopista\",\"spotify:artist:n88\",\"Nocturno 88\",\"2024-01-01\",\"https://i.scdn.co/image/aut\",\"1\",\"3\",\"78000\",\"\",\"false\",\"40\",\"ES0000000001\",\"spotify:user:davo\",\"2025-01-01T00:00:00Z\"\n";

    #[test]
    fn real_exportify_columns_map_to_the_right_fields() {
        let playlists = parse_csv(EXPORTIFY_CSV, "mi lista", "mi_lista.csv");
        let track = &playlists[0].tracks[0];
        assert_eq!(track.title, "Vía 88");
        assert_eq!(track.artist, "Nocturno 88, Lúa");
        assert_eq!(track.album, "Autopista");
        assert_eq!(track.duration, 78.0);
        assert_eq!(track.uri, "spotify:track:via");
        assert_eq!(track.cover, "https://i.scdn.co/image/aut");
    }

    #[test]
    fn downloads_folder_only_lists_exportify_files() {
        let root = scratch_dir("downloads");
        std::fs::write(root.join("mi_lista.csv"), EXPORTIFY_CSV).unwrap();
        std::fs::write(
            root.join("movimientos.csv"),
            "Fecha,Concepto,Importe\n2026-01-01,Nómina,1000\n",
        )
        .unwrap();
        std::fs::write(root.join("a_medias.zip"), b"PK\x03\x04 incompleto").unwrap();
        std::fs::write(root.join("notas.txt"), "Lúa - Bajamar\n").unwrap();
        save_exportify_zip(
            &root.join("spotify_playlists.zip"),
            &[ExportPlaylist {
                name: "Noche".into(),
                tracks: vec![ExportTrack {
                    title: "Cromo".into(),
                    artist: "Vera Nox".into(),
                    ..Default::default()
                }],
            }],
        )
        .unwrap();

        let found = find_exportify_downloads_with_inbox(&root, None, false);
        let mut names: Vec<&str> = found.files.iter().map(|file| file.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["mi_lista.csv", "spotify_playlists.zip"]);
        let csv = found
            .files
            .iter()
            .find(|file| file.name == "mi_lista.csv")
            .unwrap();
        assert_eq!((csv.playlists, csv.tracks), (1, 1));
        assert_eq!(csv.kind, "csv");
        assert_eq!(csv.playlist_names, ["mi lista"]);

        let paths: Vec<std::path::PathBuf> = found
            .files
            .iter()
            .map(|file| std::path::PathBuf::from(&file.path))
            .collect();
        let bundle = parse_files(&paths).expect("los dos archivos deberían unirse");
        let mut playlists: Vec<&str> = bundle.playlists.iter().map(|p| p.name.as_str()).collect();
        playlists.sort();
        assert_eq!(playlists, ["Noche", "mi lista"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exportify_extended_columns_skip_episodes_and_preserve_metadata() {
        let content = "\"Track URI\",\"Track Name\",\"Artist Name(s)\",\"Album Name\",\"Album Release Date\",\"Album Image URL\",\"Disc Number\",\"Track Number\",\"Track Duration (ms)\",\"ISRC\",\"Genres\"\n\
\"spotify:track:via\",\"Vía 88\",\"Nocturno 88\",\"Autopista\",\"2024-05-12\",\"https://i.scdn.co/image/aut\",\"1\",\"3\",\"78000\",\"ES0000000001\",\"synthwave, dream pop\"\n\
\"spotify:episode:pod1\",\"Un episodio\",\"Podcast\",\"Show\",\"2025-01-01\",\"\",\"\",\"\",\"600000\",\"\",\"\"\n\
\"spotify:local:L%C3%BAa:Mareas:Bajamar:88\",\"\",\"\",\"\",\"\",\"\",\"\",\"\",\"\",\"\",\"\"\n";
        let playlists = parse_csv(content, "Liked Songs", "Liked_Songs.csv");
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].source_id, "liked");
        assert_eq!(playlists[0].tracks.len(), 2);
        let first = &playlists[0].tracks[0];
        assert_eq!(first.year, Some(2024));
        assert_eq!(first.disc_number, Some(1));
        assert_eq!(first.track_number, Some(3));
        assert_eq!(first.isrc, "ES0000000001");
        assert_eq!(first.genre, "synthwave");
        assert_eq!(first.spotify_uri, "spotify:track:via");
        let local = &playlists[0].tracks[1];
        assert_eq!(local.title, "Bajamar");
        assert_eq!(local.artist, "Lúa");
        assert_eq!(local.album, "Mareas");
        assert_eq!(local.duration, 88.0);
    }

    #[test]
    fn extracts_spotify_playlists_albums_and_tracks() {
        assert_eq!(
            extract_spotify_resource(
                "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=abc"
            ),
            Some(SpotifyResource::Playlist("37i9dQZF1DXcBWIGoYBM5M".into()))
        );
        assert_eq!(
            extract_spotify_resource("https://open.spotify.com/album/4aawyAB9vmqN3uQ7FjRGTy"),
            Some(SpotifyResource::Album("4aawyAB9vmqN3uQ7FjRGTy".into()))
        );
        assert_eq!(
            extract_spotify_resource("spotify:track:4iV5W9uYEdYUVa79Axb7Rh"),
            Some(SpotifyResource::Track("4iV5W9uYEdYUVa79Axb7Rh".into()))
        );
    }
}
