// Búsqueda, importación de playlists y streaming de audio de YouTube / YouTube Music.
// En escritorio utiliza yt-dlp cuando está instalado y en Android (o sin yt-dlp)
// usa un cliente InnerTube + extractor MP4->M4A puro en Rust sin binarios externos.
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{json, Value};

use crate::models::{
    DownloadRequest, ImportedTrack, MatchCandidate, OnlineTrack, PlaybackRequest,
    YoutubeToolsStatus,
};
use crate::paths::{self, Paths};

pub fn download_dir(config: &crate::models::Config, paths: &Paths) -> PathBuf {
    if let Some(raw) = config.download_dir.as_ref() {
        let path = PathBuf::from(raw);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    paths.default_music_dir()
}

fn executable_name(name: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

pub fn find_tool(paths: &Paths, name: &str) -> Option<PathBuf> {
    // Android e iOS no permiten ejecutar binarios externos.
    if crate::platform::IS_MOBILE {
        return None;
    }
    let env_name = format!("DAVUSIC_{}", name.to_uppercase().replace('-', "_"));
    if let Ok(override_path) = std::env::var(env_name) {
        let path = PathBuf::from(override_path);
        if path.is_file() {
            return Some(path);
        }
    }
    let executable = executable_name(name);
    if name == "yt-dlp" {
        let bundled = paths.tools.join(&executable);
        if bundled.is_file() {
            return Some(bundled);
        }
        #[cfg(target_os = "linux")]
        if let Some(home) = dirs::home_dir() {
            let candidate = home.join(".local/bin/yt-dlp");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(tool) = which(&executable) {
        return Some(tool);
    }
    None
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn status(paths: &Paths, config: &crate::models::Config) -> YoutubeToolsStatus {
    let ytdlp = find_tool(paths, "yt-dlp");
    let ffmpeg = find_tool(paths, "ffmpeg");
    // La descarga usa el cliente HTTPS de Davusic: no hace falta curl ni wget.
    let can_install = !crate::platform::IS_MOBILE;
    let managed = ytdlp
        .as_ref()
        .is_some_and(|path| *path == managed_ytdlp(paths));
    let (backend, message) = if crate::platform::IS_MOBILE {
        (
            "innertube",
            "Streaming integrado listo para buscar y reproducir música directamente en el móvil.",
        )
    } else if ytdlp.is_none() {
        (
            "innertube",
            "Streaming integrado activo sin yt-dlp. Puedes instalar yt-dlp aquí si quieres conversión MP3 o flujos extra.",
        )
    } else if ffmpeg.is_none() {
        (
            "yt-dlp",
            "yt-dlp está listo. ffmpeg es opcional; solo hace falta si quieres convertir descargas.",
        )
    } else {
        (
            "yt-dlp",
            "Listo para buscar en línea y reproducir en streaming.",
        )
    };
    YoutubeToolsStatus {
        ytdlp: ytdlp.is_some(),
        ytdlp_path: ytdlp
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        ffmpeg: ffmpeg.is_some(),
        ffmpeg_path: ffmpeg
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        download_dir: download_dir(config, paths).to_string_lossy().to_string(),
        can_install,
        ytdlp_managed: managed,
        ytdlp_version: if managed {
            managed_ytdlp_version(paths).unwrap_or_default()
        } else {
            String::new()
        },
        streaming_ready: true,
        backend: backend.to_string(),
        message: message.to_string(),
    }
}

pub fn install_ytdlp(paths: &Paths) -> Result<String, String> {
    if crate::platform::IS_MOBILE {
        return Err(
            "En el móvil no se pueden ejecutar binarios externos como yt-dlp. No hace falta: el streaming integrado ya está activo."
                .into(),
        );
    }
    fs::create_dir_all(&paths.tools)
        .map_err(|error| format!("No se pudo crear la carpeta de herramientas: {error}"))?;
    let target = managed_ytdlp(paths);
    if target.is_file() {
        return Ok(target.to_string_lossy().to_string());
    }
    let release = latest_ytdlp_release()?;
    replace_managed_ytdlp(paths, &release)?;
    Ok(target.to_string_lossy().to_string())
}

/// Resultado de buscar una versión nueva de la copia de yt-dlp de Davusic.
#[derive(Debug, Clone, serde::Serialize)]
pub struct YtdlpUpdate {
    pub updated: bool,
    pub version: String,
    pub message: String,
}

/// Cada cuánto se busca solo una versión nueva de la copia de yt-dlp de Davusic.
/// YouTube cambia a menudo y un yt-dlp antiguo deja de encontrar el audio.
const YTDLP_AUTO_UPDATE_SECS: u64 = 7 * 24 * 60 * 60;

/// Ruta de la copia de yt-dlp que instala y mantiene Davusic.
pub fn managed_ytdlp(paths: &Paths) -> PathBuf {
    paths.tools.join(executable_name("yt-dlp"))
}

fn ytdlp_version_file(paths: &Paths) -> PathBuf {
    paths.tools.join("yt-dlp.version")
}

/// Versión de la copia de Davusic según la última instalación (`tag` de la release).
pub fn managed_ytdlp_version(paths: &Paths) -> Option<String> {
    let raw = fs::read_to_string(ytdlp_version_file(paths)).ok()?;
    let version = raw.lines().next()?.trim().to_string();
    (!version.is_empty()).then_some(version)
}

/// Actualiza la copia de yt-dlp de Davusic si hay una release más nueva. Con
/// `only_if_due` no hace nada hasta que pasa [`YTDLP_AUTO_UPDATE_SECS`] desde la
/// última comprobación (para la revisión automática al abrir la app). Nunca toca
/// un yt-dlp instalado por el sistema (pacman, winget, pip…).
pub fn update_managed_ytdlp(paths: &Paths, only_if_due: bool) -> Result<YtdlpUpdate, String> {
    if crate::platform::IS_MOBILE {
        return Err("En el móvil no se usa yt-dlp.".into());
    }
    let target = managed_ytdlp(paths);
    if !target.is_file() {
        return Err(
            "Davusic no ha instalado yt-dlp; si lo instalaste con el sistema, actualízalo con él."
                .into(),
        );
    }
    let marker = ytdlp_version_file(paths);
    if only_if_due {
        let age = fs::metadata(&marker)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .map(|elapsed| elapsed.as_secs());
        if age.is_some_and(|secs| secs < YTDLP_AUTO_UPDATE_SECS) {
            let version = managed_ytdlp_version(paths).unwrap_or_default();
            return Ok(YtdlpUpdate {
                updated: false,
                version,
                message: "yt-dlp se revisó hace poco.".into(),
            });
        }
    }
    let release = latest_ytdlp_release()?;
    if managed_ytdlp_version(paths).as_deref() == Some(release.version.as_str()) {
        // Renueva la fecha de la comprobación para no repetirla en una semana.
        let _ = fs::write(&marker, format!("{}\n", release.version));
        return Ok(YtdlpUpdate {
            updated: false,
            message: format!("yt-dlp ya está al día ({}).", release.version),
            version: release.version,
        });
    }
    replace_managed_ytdlp(paths, &release)?;
    Ok(YtdlpUpdate {
        updated: true,
        message: format!("yt-dlp actualizado a la versión {}.", release.version),
        version: release.version,
    })
}

struct YtdlpRelease {
    version: String,
    url: String,
    sha256: String,
}

/// Ejecutable de yt-dlp publicado para esta plataforma y arquitectura.
fn ytdlp_asset_name() -> &'static str {
    if cfg!(target_os = "windows") {
        if cfg!(target_arch = "aarch64") {
            "yt-dlp_arm64.exe"
        } else {
            "yt-dlp.exe"
        }
    } else if cfg!(target_os = "macos") {
        "yt-dlp_macos"
    } else if cfg!(target_arch = "aarch64") {
        "yt-dlp_linux_aarch64"
    } else {
        "yt-dlp_linux"
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// Suma SHA-256 de `asset` en un `SHA2-256SUMS` de yt-dlp (`<hash>  <archivo>`).
fn sha256_from_sums(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        (name == asset && is_sha256_hex(hash)).then(|| hash.to_ascii_lowercase())
    })
}

/// Última release de yt-dlp: versión, enlace del ejecutable y su SHA-256.
fn latest_ytdlp_release() -> Result<YtdlpRelease, String> {
    const API: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";
    const DOWNLOADS: &str = "https://github.com/yt-dlp/yt-dlp/releases/download/";
    let client = crate::net::blocking_client()?;
    let release: Value = client
        .get(API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| format!("No se pudo consultar la última versión de yt-dlp: {error}"))?
        .json()
        .map_err(|error| format!("Respuesta inesperada de GitHub: {error}"))?;
    let version = release["tag_name"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    let assets = release["assets"].as_array().cloned().unwrap_or_default();
    let asset_named = |name: &str| {
        assets
            .iter()
            .find(|asset| asset["name"].as_str() == Some(name))
            .cloned()
    };
    let asset_name = ytdlp_asset_name();
    let asset = asset_named(asset_name)
        .ok_or_else(|| format!("La release de yt-dlp no incluye {asset_name}."))?;
    let url = asset["browser_download_url"]
        .as_str()
        .filter(|url| url.starts_with(DOWNLOADS))
        .ok_or("La release de yt-dlp no tiene un enlace de descarga válido.")?
        .to_string();
    // GitHub publica el SHA-256 de cada archivo; si faltara, se usa SHA2-256SUMS.
    let sha256 = asset["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|hash| is_sha256_hex(hash))
        .map(str::to_ascii_lowercase)
        .or_else(|| {
            let sums = asset_named("SHA2-256SUMS")?;
            let sums_url = sums["browser_download_url"].as_str()?;
            if !sums_url.starts_with(DOWNLOADS) {
                return None;
            }
            let text = client
                .get(sums_url)
                .send()
                .ok()?
                .error_for_status()
                .ok()?
                .text()
                .ok()?;
            sha256_from_sums(&text, asset_name)
        })
        .ok_or(
            "yt-dlp no publica la suma SHA-256 de su ejecutable; no se instala sin verificar.",
        )?;
    if version.is_empty() {
        return Err("No se pudo leer la versión de yt-dlp.".into());
    }
    Ok(YtdlpRelease {
        version,
        url,
        sha256,
    })
}

/// Descarga el ejecutable, comprueba su SHA-256 y lo pone en su sitio. Sin curl
/// ni wget: el mismo cliente HTTPS de Davusic sirve en Linux y en Windows.
fn replace_managed_ytdlp(paths: &Paths, release: &YtdlpRelease) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let target = managed_ytdlp(paths);
    let tmp = paths.tools.join("yt-dlp.download");
    let client = crate::net::blocking_client_builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .user_agent(format!("Davusic/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| format!("No se pudo preparar la descarga: {error}"))?;
    let download = || -> Result<String, String> {
        let mut response = client
            .get(&release.url)
            .send()
            .and_then(|response| response.error_for_status())
            .map_err(|error| format!("La descarga de yt-dlp falló: {error}"))?;
        let mut file = fs::File::create(&tmp)
            .map_err(|error| format!("No se pudo escribir yt-dlp: {error}"))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = response
                .read(&mut buffer)
                .map_err(|error| format!("La descarga de yt-dlp se cortó: {error}"))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            file.write_all(&buffer[..read])
                .map_err(|error| format!("No se pudo escribir yt-dlp: {error}"))?;
        }
        file.sync_all()
            .map_err(|error| format!("No se pudo escribir yt-dlp: {error}"))?;
        Ok(hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    };
    let digest = match download() {
        Ok(digest) => digest,
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            return Err(error);
        }
    };
    if digest != release.sha256 {
        let _ = fs::remove_file(&tmp);
        return Err(
            "El yt-dlp descargado no coincide con su suma SHA-256 publicada; se ha descartado."
                .into(),
        );
    }
    let size = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    if size < 1_000_000 {
        let _ = fs::remove_file(&tmp);
        return Err("El archivo descargado de yt-dlp no parece válido.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
    }
    if let Err(error) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "No se pudo activar yt-dlp (¿se está usando ahora mismo?): {error}"
        ));
    }
    let _ = fs::write(ytdlp_version_file(paths), format!("{}\n", release.version));
    Ok(())
}

pub fn search_with_limit(
    paths: &Paths,
    query: &str,
    limit: usize,
) -> Result<Vec<MatchCandidate>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let count = limit.clamp(1, 20);
    if let Some(bin) = find_tool(paths, "yt-dlp") {
        if let Ok(found) = flat_search_with_bin(&bin, &format!("ytsearch{count}:{query}"), count) {
            if !found.is_empty() {
                return Ok(found);
            }
        }
    }
    innertube_web_search(query, count)
}

/// Filtro «Canciones» de YouTube Music: devuelve la pista de audio oficial en
/// lugar de videoclips, directos o vídeos con letra.
const MUSIC_SONGS_FILTER: &str = "EgWKAQIIAWoKEAoQAxAEEAkQBQ%3D%3D";
const MUSIC_SONGS_FILTER_RAW: &str = "EgWKAQIIAWoKEAoQAxAEEAkQBQ==";

/// Busca en el catálogo de canciones de YouTube Music. En escritorio intenta yt-dlp
/// cuando está presente y en Android / sin binarios consulta InnerTube directamente.
pub fn search_music(
    paths: &Paths,
    query: &str,
    limit: usize,
) -> Result<Vec<MatchCandidate>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let count = limit.clamp(1, 20);
    if let Some(bin) = find_tool(paths, "yt-dlp") {
        let target = format!(
            "https://music.youtube.com/search?q={}&sp={MUSIC_SONGS_FILTER}",
            crate::spotify::url_encode(query)
        );
        if let Ok(mut found) = flat_search_with_bin(&bin, &target, count) {
            found.retain(|candidate| !candidate.video_id.is_empty());
            for candidate in &mut found {
                candidate.url = format!("https://www.youtube.com/watch?v={}", candidate.video_id);
            }
            if !found.is_empty() {
                return Ok(found);
            }
        }
    }
    innertube_music_search(query, count)
}

fn flat_search_with_bin(
    bin: &Path,
    target: &str,
    count: usize,
) -> Result<Vec<MatchCandidate>, String> {
    let output = crate::platform::console_command(bin)
        .args([
            "--ignore-config",
            "--no-warnings",
            "--ignore-errors",
            "--skip-download",
            "--flat-playlist",
            "--socket-timeout",
            "15",
            "--retries",
            "1",
            "--playlist-end",
        ])
        .arg(count.to_string())
        .arg("--dump-single-json")
        // `--` impide que un enlace manipulado que empiece por `-` se lea como opción.
        .arg("--")
        .arg(target)
        .output()
        .map_err(|error| format!("No se pudo ejecutar yt-dlp: {error}"))?;
    if !output.status.success() && output.stdout.is_empty() {
        return Err(format!(
            "La búsqueda en YouTube falló: {}",
            tail(&String::from_utf8_lossy(&output.stderr), 3)
        ));
    }
    let data: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "YouTube devolvió una respuesta que no se pudo leer.".to_string())?;
    let entries = data
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| data.as_array().cloned())
        .unwrap_or_default();
    Ok(entries.iter().filter_map(candidate_from_entry).collect())
}

fn candidate_from_entry(entry: &Value) -> Option<MatchCandidate> {
    let title = entry
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if title.is_empty() {
        return None;
    }
    let raw_id = entry.get("id").and_then(Value::as_str).unwrap_or("");
    let video_id = video_id(raw_id)
        .or_else(|| {
            entry
                .get("webpage_url")
                .and_then(Value::as_str)
                .and_then(video_id)
        })
        .or_else(|| entry.get("url").and_then(Value::as_str).and_then(video_id))
        .unwrap_or_default();
    let url = entry
        .get("webpage_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            let raw = entry.get("url").and_then(Value::as_str).unwrap_or("");
            if raw.starts_with("http") {
                Some(raw.to_string())
            } else if !video_id.is_empty() {
                Some(format!("https://www.youtube.com/watch?v={video_id}"))
            } else if is_video_id(raw) {
                Some(format!("https://www.youtube.com/watch?v={raw}"))
            } else {
                None
            }
        })?;
    let channel = entry
        .get("channel")
        .and_then(Value::as_str)
        .or_else(|| entry.get("uploader").and_then(Value::as_str))
        .or_else(|| entry.get("creator").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let duration = entry.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
    let thumbnail = if video_id.is_empty() {
        String::new()
    } else {
        thumbnail_url(&video_id)
    };
    Some(MatchCandidate {
        url,
        title: title.to_string(),
        channel,
        duration,
        score: 0,
        video_id,
        thumbnail,
    })
}

pub fn search_catalog(paths: &Paths, query: &str) -> Result<Vec<OnlineTrack>, String> {
    let candidates = search_with_limit(paths, query, 12)?;
    Ok(candidates.into_iter().map(online_from_candidate).collect())
}

fn online_from_candidate(candidate: MatchCandidate) -> OnlineTrack {
    let video_id = if candidate.video_id.is_empty() {
        video_id(&candidate.url).unwrap_or_default()
    } else {
        candidate.video_id.clone()
    };
    let (title, artist) = split_title_artist(&candidate.title, &candidate.channel);
    let id = if video_id.is_empty() {
        format!("stream-{:016x}", paths::stable_hash(&candidate.url))
    } else {
        format!("stream-{video_id}")
    };
    OnlineTrack {
        id,
        title,
        artist,
        album: "Streaming".into(),
        duration: candidate.duration,
        uri: candidate.url,
        cover: if video_id.is_empty() {
            candidate.thumbnail
        } else {
            thumbnail_url(&video_id)
        },
        source: "stream".into(),
        format: "Streaming".into(),
    }
}

fn split_title_artist(title: &str, channel: &str) -> (String, String) {
    let artist = channel
        .trim_end_matches(" - Topic")
        .trim_end_matches("VEVO")
        .trim();
    if !artist.is_empty() {
        let prefix = format!("{artist} - ");
        if let Some(rest) = title.strip_prefix(&prefix) {
            return (rest.trim().to_string(), artist.to_string());
        }
        return (title.to_string(), artist.to_string());
    }
    if let Some((left, right)) = title.split_once(" - ") {
        return (right.trim().to_string(), left.trim().to_string());
    }
    (title.to_string(), String::new())
}

/// Primer artista de una lista «A, B; C» o «A feat. B». Es el que suele dar nombre al canal.
pub fn primary_artist(artist: &str) -> &str {
    let base = artist.split([',', ';']).next().unwrap_or("").trim();
    let lower = base.to_ascii_lowercase();
    for marker in [" feat. ", " ft. ", " featuring ", " feat ", " ft "] {
        if let Some(idx) = lower.find(marker) {
            let head = base[..idx].trim();
            if !head.is_empty() {
                return head;
            }
        }
    }
    base
}

/// Extrae el primer artista antes de `&` o `x` si el artista principal es una colaboración.
fn lead_artist_fallback(artist: &str) -> &str {
    let base = primary_artist(artist);
    for sep in [" & ", " x ", " / "] {
        if let Some((head, _)) = base.split_once(sep) {
            let head = head.trim();
            if head.len() >= 2 {
                return head;
            }
        }
    }
    base
}

/// Spotify escribe las ediciones de lanzamiento como «Título - Remastered 2011».
/// Ese ruido editorial casi nunca aparece igual en YouTube; en cambio variantes
/// de grabación («Live», «Acoustic», «Remix») sí importan y no se recortan.
fn core_title(title: &str) -> &str {
    const EDITION_WORDS: [&str; 16] = [
        "remaster",
        "version",
        "versión",
        "edit",
        "mono",
        "stereo",
        "deluxe",
        "bonus",
        "single",
        "feat",
        "from ",
        "original",
        "anniversary",
        "explicit",
        "clean",
        "soundtrack",
    ];
    if let Some((head, rest)) = title.split_once(" - ") {
        let rest = rest.to_lowercase();
        if !head.trim().is_empty() && EDITION_WORDS.iter().any(|word| rest.contains(word)) {
            return head.trim();
        }
    }
    title
}

/// Palabras en minúsculas separadas y rodeadas por un espacio, para buscar
/// términos completos («live» no debe coincidir con «Alive»).
fn padded_words(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push(' ');
    let mut last_space = true;
    for ch in value.chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    if !last_space {
        out.push(' ');
    }
    out
}

pub fn score_candidate(
    candidate: &MatchCandidate,
    title: &str,
    artist: &str,
    duration: f64,
) -> i64 {
    let q_title = normalize(core_title(title));
    let q_artist = normalize(artist);
    let q_main = normalize(primary_artist(artist));
    let q_lead = normalize(lead_artist_fallback(artist));
    let c_title = normalize(&candidate.title);
    let c_channel = normalize(&candidate.channel);
    let mut score: i64 = 0;

    if !q_title.is_empty() {
        if c_title == q_title {
            score += 42;
        } else if c_title.contains(&q_title) {
            score += 32;
        } else if c_title.len() >= 4 && q_title.contains(&c_title) {
            score += 24;
        } else {
            let wanted: Vec<&str> = q_title.split_whitespace().collect();
            let found = wanted
                .iter()
                .filter(|token| token.len() > 1 && c_title.contains(**token))
                .count();
            if !wanted.is_empty() {
                score += ((found as f64 / wanted.len() as f64) * 24.0) as i64;
            }
        }
    }
    if !q_artist.is_empty() {
        let channel_matches = !c_channel.is_empty()
            && (c_channel.contains(&q_artist)
                || q_artist.contains(&c_channel)
                || (!q_main.is_empty() && c_channel.contains(&q_main))
                || (!q_lead.is_empty() && c_channel.contains(&q_lead)));
        if channel_matches {
            score += 26;
        }
        if c_title.contains(&q_artist)
            || (!q_main.is_empty() && c_title.contains(&q_main))
            || (!q_lead.is_empty() && c_title.contains(&q_lead))
        {
            score += 10;
        }
    }
    if candidate.channel.ends_with(" - Topic") {
        score += 8;
    }
    if duration > 0.0 && candidate.duration > 0.0 {
        let diff = (duration - candidate.duration).abs();
        score += if diff <= 3.0 {
            20
        } else if diff <= 8.0 {
            13
        } else if diff <= 20.0 {
            4
        } else if diff <= 45.0 {
            -4
        } else {
            -16
        };
    }
    let wanted_words = padded_words(&format!("{title} {artist}"));
    let found_words = padded_words(&candidate.title);
    for bad in [
        "cover",
        "karaoke",
        "instrumental",
        "nightcore",
        "sped up",
        "slowed",
        "reaction",
        "tutorial",
        "8d audio",
        "bass boosted",
    ] {
        let needle = format!(" {bad} ");
        if found_words.contains(&needle) && !wanted_words.contains(&needle) {
            score -= 22;
        }
    }
    for bad in ["live", "remix", "acoustic", "version", "en vivo", "directo"] {
        let needle = format!(" {bad} ");
        if found_words.contains(&needle) && !wanted_words.contains(&needle) {
            score -= 9;
        }
    }
    if has_unexpected_edition(&candidate.title, &wanted_words) {
        score -= 14;
    }
    if candidate.url.contains("list=") {
        score -= 4;
    }
    score
}

/// Indica si el título trae entre paréntesis algo que no se pidió y que no es
/// relleno habitual («Official Video», «Remastered 2011»): suele delatar otra
/// grabación, como «(From the BBC)» o «(Made Famous by…)».
fn has_unexpected_edition(candidate_title: &str, wanted_words: &str) -> bool {
    const FILLER: [&str; 40] = [
        "official",
        "oficial",
        "video",
        "vídeo",
        "videoclip",
        "audio",
        "lyric",
        "lyrics",
        "letra",
        "remaster",
        "remastered",
        "remasterizado",
        "hd",
        "hq",
        "4k",
        "visualizer",
        "music",
        "clip",
        "feat",
        "ft",
        "with",
        "con",
        "explicit",
        "clean",
        "the",
        "a",
        "de",
        "y",
        "and",
        "original",
        "album",
        "single",
        "mv",
        "stereo",
        "mono",
        "version",
        "versión",
        "prod",
        "by",
        "from",
    ];
    let mut inside = String::new();
    let mut depth = 0u32;
    for ch in candidate_title.chars() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                inside.push(' ');
            }
            _ if depth > 0 => inside.push(ch),
            _ => {}
        }
    }
    let words = padded_words(&inside);
    let mut unexpected = words.split_whitespace().filter(|word| {
        !FILLER.contains(word)
            && !word.chars().all(|ch| ch.is_ascii_digit())
            && !wanted_words.contains(&format!(" {word} "))
    });
    unexpected.next().is_some()
}

/// Puntuación mínima para dar una coincidencia por buena sin preguntar.
pub const CONFIDENT_SCORE: i64 = 40;

/// Busca una canción por sus metadatos y devuelve candidatos ordenados.
///
/// Se consultan a la vez el catálogo de canciones de YouTube Music (la pista
/// de audio oficial, pero sin canal ni duración que comprobar) y la búsqueda
/// general de YouTube (videoclips, pero con canal y duración). Un vídeo cuya
/// duración y canal cuadran gana; si no, se prefiere la canción de YouTube Music.
pub fn resolve_candidates(
    paths: &Paths,
    title: &str,
    artist: &str,
    duration: f64,
) -> Result<Vec<MatchCandidate>, String> {
    let title = title.trim();
    let main = primary_artist(artist);
    let query = match (main.is_empty(), title.is_empty()) {
        (true, true) => return Ok(Vec::new()),
        (true, false) => title.to_string(),
        (false, true) => main.to_string(),
        (false, false) => format!("{main} {title}"),
    };

    let (music, general) = std::thread::scope(|scope| {
        let music = scope.spawn(|| search_music(paths, &query, 4));
        let general = search_with_limit(paths, &query, 5);
        let music = music
            .join()
            .unwrap_or_else(|_| Err("La búsqueda en YouTube Music se interrumpió.".into()));
        (music, general)
    });

    let mut out: Vec<MatchCandidate> = Vec::new();
    if let Ok(found) = &general {
        for candidate in found {
            let mut candidate = candidate.clone();
            candidate.score = score_candidate(&candidate, title, artist, duration);
            out.push(candidate);
        }
    }
    if let Ok(found) = music {
        for (index, mut candidate) in found.into_iter().enumerate() {
            if !candidate.channel.is_empty() || candidate.duration > 0.0 {
                let scored = score_candidate(&candidate, title, artist, duration);
                let title_bonus = if score_candidate(&candidate, title, "", 0.0) >= 24 {
                    14 - (index as i64 * 2)
                } else {
                    0
                };
                candidate.score = scored + title_bonus;
            } else {
                let base = score_candidate(&candidate, title, "", 0.0);
                // Solo se premia cuando el título cuadra: no hay más datos que verificar.
                candidate.score = if base >= 24 {
                    base + 34 - (index as i64 * 3)
                } else {
                    base
                };
            }
            if candidate.channel.is_empty() {
                candidate.channel = "YouTube Music".into();
            }
            if let Some(existing) = out
                .iter_mut()
                .find(|other| other.video_id == candidate.video_id)
            {
                // Ya está puntuado con canal y duración reales: eso manda.
                // Estar además en el catálogo de canciones solo suma un poco.
                existing.score += 6;
            } else {
                out.push(candidate);
            }
        }
    } else {
        general?;
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.score));
    out.truncate(6);
    Ok(out)
}

fn normalize(value: &str) -> String {
    let mut out = String::new();
    let mut depth = 0i32;
    let mut last_space = true;
    for ch in value.chars().flat_map(char::to_lowercase) {
        match ch {
            '(' | '[' => {
                depth += 1;
                continue;
            }
            ')' | ']' => {
                depth -= 1;
                if depth < 0 {
                    depth = 0;
                }
                continue;
            }
            _ => {}
        }
        if depth > 0 {
            continue;
        }
        let folded = match ch {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            '&' => ' ',
            other => other,
        };
        if folded.is_alphanumeric() {
            for lower in folded.to_lowercase() {
                out.push(lower);
            }
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    const NOISE: [&str; 9] = [
        "feat", "ft", "official", "video", "audio", "lyrics", "lyric", "hd", "hq",
    ];
    out.split_whitespace()
        .filter(|word| !NOISE.contains(word))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn fetch_flat_playlist(
    paths: &Paths,
    url: &str,
) -> Result<(String, Vec<ImportedTrack>), String> {
    if let Some(bin) = find_tool(paths, "yt-dlp") {
        if let Ok(parsed) = fetch_flat_playlist_with_bin(&bin, url) {
            return Ok(parsed);
        }
    }
    innertube_playlist(url)
}

fn fetch_flat_playlist_with_bin(
    bin: &Path,
    url: &str,
) -> Result<(String, Vec<ImportedTrack>), String> {
    let output = crate::platform::console_command(bin)
        .args([
            "--ignore-config",
            "--no-warnings",
            "--ignore-errors",
            "--skip-download",
            "--flat-playlist",
            "--socket-timeout",
            "20",
            "--retries",
            "1",
            "--dump-single-json",
            "--",
        ])
        .arg(url)
        .output()
        .map_err(|error| format!("No se pudo ejecutar yt-dlp: {error}"))?;
    if !output.status.success() && output.stdout.is_empty() {
        return Err(format!(
            "No se pudo leer la playlist de YouTube: {}",
            tail(&String::from_utf8_lossy(&output.stderr), 3)
        ));
    }
    let data: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "YouTube devolvió una lista que no se pudo interpretar.".to_string())?;
    let name = data
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.trim().is_empty() && *title != "NA")
        .unwrap_or("Playlist de YouTube")
        .to_string();
    let entries = data
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| data.as_array().cloned())
        .unwrap_or_else(|| vec![data.clone()]);
    let mut tracks = Vec::new();
    for entry in entries.into_iter().take(500) {
        let title = entry
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() || title == "[Private video]" || title == "[Deleted video]" {
            continue;
        }
        let video_id = entry
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let uri = entry
            .get("webpage_url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                let raw = entry.get("url").and_then(Value::as_str).unwrap_or("");
                if raw.starts_with("http") {
                    Some(raw.to_string())
                } else if !video_id.is_empty() {
                    Some(format!("https://www.youtube.com/watch?v={video_id}"))
                } else if raw.len() <= 14 && !raw.is_empty() {
                    Some(format!("https://www.youtube.com/watch?v={raw}"))
                } else {
                    None
                }
            })
            .unwrap_or_default();
        let channel = entry
            .get("channel")
            .and_then(Value::as_str)
            .or_else(|| entry.get("uploader").and_then(Value::as_str))
            .or_else(|| entry.get("creator").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let artist = channel
            .trim_end_matches(" - Topic")
            .trim_end_matches("VEVO")
            .trim()
            .to_string();
        let duration = entry.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
        let (title, artist) = if artist.is_empty() {
            if let Some((artist, title)) = title.split_once(" - ") {
                (title.trim().to_string(), artist.trim().to_string())
            } else {
                (title, artist)
            }
        } else {
            (title, artist)
        };
        let cover = if is_video_id(&video_id) {
            thumbnail_url(&video_id)
        } else {
            String::new()
        };
        tracks.push(ImportedTrack {
            id: String::new(),
            title,
            artist,
            album: String::new(),
            duration,
            uri,
            cover,
            ..Default::default()
        });
    }
    if tracks.is_empty() {
        return Err("La playlist de YouTube no contiene pistas visibles.".into());
    }
    Ok((name, tracks))
}

pub fn download_one(
    paths: &Paths,
    request: &DownloadRequest,
    dir: &Path,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir)
        .map_err(|error| format!("No se pudo crear la carpeta de descargas: {error}"))?;
    let Some(bin) = find_tool(paths, "yt-dlp") else {
        return innertube_download_to_dir(request, dir);
    };
    let ffmpeg = find_tool(paths, "ffmpeg");
    let template = dir.join("%(title)s [%(id)s].%(ext)s");
    let mut command = crate::platform::console_command(bin);
    command.args([
        "--ignore-config",
        "--no-warnings",
        "--no-playlist",
        "--extract-audio",
        "--audio-format",
        "mp3",
        "--audio-quality",
        "0",
        "--embed-thumbnail",
        "--convert-thumbnails",
        "jpg",
        "--add-metadata",
        "--no-mtime",
        "--print",
        "after_move:filepath",
        "--newline",
        "-o",
    ]);
    command.arg(&template);
    if let Some(ffmpeg) = ffmpeg {
        command.arg("--ffmpeg-location").arg(ffmpeg);
    }
    command.arg("--").arg(&request.url);
    let output = command
        .output()
        .map_err(|error| format!("No se pudo ejecutar yt-dlp: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut downloaded: Option<PathBuf> = None;
    for line in stdout.lines().rev() {
        let candidate = line.trim();
        if candidate.is_empty() || candidate.starts_with('[') {
            continue;
        }
        let path = PathBuf::from(candidate);
        if path.is_absolute() && path.is_file() {
            downloaded = Some(path);
            break;
        }
    }
    if downloaded.is_none() {
        // Respaldo: el archivo más reciente de la carpeta creado durante esta descarga.
        if let Ok(entries) = fs::read_dir(dir) {
            let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !matches!(
                    ext.as_str(),
                    "mp3" | "m4a" | "opus" | "ogg" | "flac" | "webm"
                ) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                let Ok(modified) = meta.modified() else {
                    continue;
                };
                if newest
                    .as_ref()
                    .is_none_or(|(current, _)| modified > *current)
                {
                    newest = Some((modified, path));
                }
            }
            downloaded = newest.map(|(_, path)| path);
        }
    }
    if !output.status.success() && downloaded.is_none() {
        let error = tail(&String::from_utf8_lossy(&output.stderr), 4);
        return Err(if error.is_empty() {
            "yt-dlp no pudo descargar esta pista.".into()
        } else {
            format!("No se pudo descargar: {error}")
        });
    }
    downloaded.ok_or_else(|| {
        "La descarga terminó, pero no se encontró el archivo resultante.".to_string()
    })
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let start = all.len().saturating_sub(lines);
    all[start..].join(" · ")
}

/// Convierte un enlace directo de YouTube en una coincidencia sin volver a buscar.
pub fn direct_candidate(uri: &str) -> Option<MatchCandidate> {
    let id = video_id(uri)?;
    Some(MatchCandidate {
        url: format!("https://www.youtube.com/watch?v={id}"),
        title: "Coincidencia directa de YouTube".into(),
        channel: String::new(),
        duration: 0.0,
        score: 100,
        video_id: id.clone(),
        thumbnail: thumbnail_url(&id),
    })
}

pub fn is_video_id(value: &str) -> bool {
    let value = value.trim();
    value.len() == 11
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

pub fn video_id(uri: &str) -> Option<String> {
    let raw = uri.trim();
    if raw.is_empty() {
        return None;
    }
    if is_video_id(raw) {
        return Some(raw.to_string());
    }
    let lower = raw.to_ascii_lowercase();
    let extract_after = |marker: &str| -> Option<String> {
        let start = lower.find(marker)? + marker.len();
        let slice = raw.get(start..)?;
        let id: String = slice
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
            .collect();
        if is_video_id(&id) {
            Some(id)
        } else {
            None
        }
    };
    if let Some(id) = extract_after("v=") {
        return Some(id);
    }
    if let Some(id) = extract_after("youtu.be/") {
        return Some(id);
    }
    if let Some(id) = extract_after("/shorts/") {
        return Some(id);
    }
    if let Some(id) = extract_after("/embed/") {
        return Some(id);
    }
    None
}

pub fn canonical_watch_url(uri: &str) -> Option<String> {
    video_id(uri).map(|id| format!("https://www.youtube.com/watch?v={id}"))
}

pub fn thumbnail_url(video_id: &str) -> String {
    format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")
}

pub fn needs_prepare(request: &PlaybackRequest) -> bool {
    if request.source == "demo" {
        return false;
    }
    let path = request.path.trim();
    let uri = request.uri.trim();
    if !path.is_empty() {
        let file = PathBuf::from(path);
        if file.is_file() {
            return false;
        }
    }
    request.source == "stream"
        || path.starts_with("http://")
        || path.starts_with("https://")
        || uri.starts_with("http://")
        || uri.starts_with("https://")
        || is_video_id(path)
        || is_video_id(uri)
        || video_id(path).is_some()
        || video_id(uri).is_some()
}

#[derive(Clone, Debug)]
pub struct PreparedStream {
    pub path: PathBuf,
    pub duration: f64,
    pub video_id: String,
    pub url: String,
    pub cover: String,
}

/// Enlaces que solo sirven como metadatos: Spotify protege su audio con DRM,
/// así que la canción hay que buscarla por título y artista.
pub fn is_metadata_only(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    lower.starts_with("spotify:")
        || lower.contains("open.spotify.com")
        || lower.contains("spotify.link")
}

pub fn prepare_playback_with_codec(
    paths: &Paths,
    hint: &str,
    title: &str,
    artist: &str,
    duration: f64,
    codec: &str,
) -> Result<PreparedStream, String> {
    let hint = hint.trim();
    let url = if let Some(url) = canonical_watch_url(hint) {
        url
    } else if (hint.starts_with("http://") || hint.starts_with("https://"))
        && !is_metadata_only(hint)
    {
        hint.to_string()
    } else {
        resolve_url(paths, title, artist, duration)?
    };
    fetch_audio_with_codec(paths, &url, codec)
}

/// Resuelve una canción a su enlace de YouTube, recordando el resultado para
/// no repetir la búsqueda la próxima vez. Un cerrojo por clave evita búsquedas
/// duplicadas si la precarga y el usuario piden la misma pista a la vez.
static RESOLVE_LOCKS: parking_lot::Mutex<Option<DownloadLocks>> = parking_lot::Mutex::new(None);

fn resolve_lock(key: &str) -> std::sync::Arc<parking_lot::Mutex<()>> {
    RESOLVE_LOCKS
        .lock()
        .get_or_insert_with(Default::default)
        .entry(key.to_string())
        .or_default()
        .clone()
}

fn resolve_url(paths: &Paths, title: &str, artist: &str, duration: f64) -> Result<String, String> {
    // La interfaz rellena así las pistas sin artista; no debe entrar en la búsqueda.
    let artist = if artist.trim() == "Artista desconocido" {
        ""
    } else {
        artist
    };
    if title.trim().is_empty() && artist.trim().is_empty() {
        return Err("No hay título ni enlace para reproducir esta pista.".into());
    }
    if let Some(id) = cached_match(paths, title, artist) {
        return Ok(format!("https://www.youtube.com/watch?v={id}"));
    }
    let key = match_key(title, artist);
    let lock = resolve_lock(&key);
    let _resolving = lock.lock();
    if let Some(id) = cached_match(paths, title, artist) {
        return Ok(format!("https://www.youtube.com/watch?v={id}"));
    }
    let found = resolve_candidates(paths, title, artist, duration)?;
    let best = found
        .first()
        .ok_or_else(|| "No encontré esa canción para reproducirla.".to_string())?;
    if best.score >= CONFIDENT_SCORE && !best.video_id.is_empty() {
        remember_match(paths, title, artist, &best.video_id);
    }
    Ok(best.url.clone())
}

// ---------- caché de coincidencias ----------

type MatchMap = std::collections::HashMap<String, String>;

static MATCHES: parking_lot::Mutex<Option<MatchMap>> = parking_lot::Mutex::new(None);
const MAX_MATCHES: usize = 20_000;

fn matches_file(paths: &Paths) -> PathBuf {
    paths.cache_dir.join("matches.json")
}

pub fn match_key(title: &str, artist: &str) -> String {
    format!(
        "{}|{}",
        normalize(primary_artist(artist)),
        normalize(core_title(title))
    )
}

fn with_matches<T>(paths: &Paths, action: impl FnOnce(&mut MatchMap) -> T) -> T {
    let mut guard = MATCHES.lock();
    let map = guard.get_or_insert_with(|| {
        fs::read(matches_file(paths))
            .ok()
            .and_then(|raw| serde_json::from_slice::<MatchMap>(&raw).ok())
            .unwrap_or_default()
    });
    action(map)
}

pub fn cached_match(paths: &Paths, title: &str, artist: &str) -> Option<String> {
    let key = match_key(title, artist);
    if key.len() < 3 {
        return None;
    }
    with_matches(paths, |map| map.get(&key).cloned()).filter(|id| is_video_id(id))
}

pub fn remember_match_mem(paths: &Paths, title: &str, artist: &str, video_id: &str) -> bool {
    let key = match_key(title, artist);
    if key.len() < 3 || !is_video_id(video_id) {
        return false;
    }
    with_matches(paths, |map| {
        if map.get(&key).map(String::as_str) == Some(video_id) {
            return false;
        }
        if map.len() >= MAX_MATCHES {
            let mut keep = true;
            map.retain(|_, _| {
                keep = !keep;
                keep
            });
        }
        map.insert(key, video_id.to_string());
        true
    })
}

pub fn flush_matches(paths: &Paths) {
    let snapshot = with_matches(paths, |map| map.clone());
    let _ = paths::write_json_atomic(&matches_file(paths), &snapshot);
}

pub fn remember_match(paths: &Paths, title: &str, artist: &str, video_id: &str) {
    if remember_match_mem(paths, title, artist, video_id) {
        flush_matches(paths);
    }
}

/// Olvida las coincidencias en memoria (restablecimiento de fábrica).
pub fn forget_matches() {
    *MATCHES.lock() = None;
}

// ---------- descarga a la caché de streaming ----------

type DownloadLocks = std::collections::HashMap<String, std::sync::Arc<parking_lot::Mutex<()>>>;

/// Un cerrojo por vídeo: la precarga y el «play» pueden pedir la misma pista a
/// la vez y dos yt-dlp no deben escribir el mismo archivo.
static DOWNLOADS: parking_lot::Mutex<Option<DownloadLocks>> = parking_lot::Mutex::new(None);

fn download_lock(id: &str) -> std::sync::Arc<parking_lot::Mutex<()>> {
    DOWNLOADS
        .lock()
        .get_or_insert_with(Default::default)
        .entry(id.to_string())
        .or_default()
        .clone()
}

fn format_selector_for_codec(codec: &str) -> &'static str {
    match codec.trim().to_ascii_lowercase().as_str() {
        "opus" => "bestaudio[acodec^=opus]/bestaudio[ext=webm]/bestaudio[ext=m4a]/bestaudio/best",
        "m4a" | "aac" => {
            "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]/bestaudio[acodec^=opus]/bestaudio/best"
        }
        _ => "bestaudio[ext=m4a]/bestaudio[acodec^=opus]/bestaudio[ext=webm]/bestaudio/best",
    }
}

fn fetch_audio_with_codec(paths: &Paths, url: &str, codec: &str) -> Result<PreparedStream, String> {
    let id = video_id(url).unwrap_or_else(|| format!("{:016x}", paths::stable_hash(url)));
    let cover = if video_id(url).is_some() {
        thumbnail_url(&id)
    } else {
        String::new()
    };
    let lock = download_lock(&id);
    let _downloading = lock.lock();
    if let Some(existing) = find_cached(paths, &id) {
        // Marca el archivo como recién usado para que la poda respete lo que se escucha.
        if let Ok(file) = fs::File::options().append(true).open(&existing) {
            let _ = file.set_modified(std::time::SystemTime::now());
        }
        return Ok(PreparedStream {
            path: existing,
            duration: 0.0,
            video_id: id,
            url: url.to_string(),
            cover,
        });
    }
    prune_stream_cache(paths);
    let _ = fs::create_dir_all(&paths.streams);
    if let Some(bin) = find_tool(paths, "yt-dlp") {
        if let Ok(prepared) = fetch_audio_with_bin(paths, &bin, &id, &cover, url, codec) {
            return Ok(prepared);
        }
    }
    innertube_fetch_audio_to_streams(paths, &id, &cover, url)
}

fn fetch_audio_with_bin(
    paths: &Paths,
    bin: &Path,
    id: &str,
    cover: &str,
    url: &str,
    codec: &str,
) -> Result<PreparedStream, String> {
    let template = paths.streams.join("%(id)s.%(ext)s");
    let format_selector = format_selector_for_codec(codec);
    let output = crate::platform::console_command(bin)
        .args([
            "--ignore-config",
            "--no-warnings",
            "--no-playlist",
            "--no-mtime",
            "--newline",
            "--socket-timeout",
            "20",
            "--retries",
            "2",
            "-f",
            format_selector,
            "--print",
            "after_move:filepath",
            "--print",
            "filepath",
            "-o",
        ])
        .arg(&template)
        .arg("--")
        .arg(url)
        .output()
        .map_err(|error| format!("No se pudo preparar el audio: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut downloaded: Option<PathBuf> = None;
    for line in stdout.lines().rev() {
        let candidate = line.trim();
        if candidate.is_empty() || candidate.starts_with('[') {
            continue;
        }
        let path = PathBuf::from(candidate);
        if path.is_file() {
            downloaded = Some(path);
            break;
        }
    }
    if downloaded.is_none() {
        downloaded = find_cached(paths, id);
    }
    if !output.status.success() && downloaded.is_none() {
        let error = tail(&String::from_utf8_lossy(&output.stderr), 4);
        return Err(if error.is_empty() {
            "No se pudo abrir esta canción para streamearla.".into()
        } else {
            format!("No se pudo abrir el audio: {error}")
        });
    }
    let path = downloaded.ok_or_else(|| {
        "La canción se resolvió, pero no quedó un archivo de audio reproducible.".to_string()
    })?;
    Ok(PreparedStream {
        path,
        duration: 0.0,
        video_id: id.to_string(),
        url: url.to_string(),
        cover: cover.to_string(),
    })
}

fn find_cached(paths: &Paths, id: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(&paths.streams).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.file_stem().and_then(|stem| stem.to_str()) != Some(id) {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "m4a" | "webm" | "opus" | "ogg" | "mp3" | "mka" | "mp4" | "wav" | "flac" | "aac"
        ) {
            continue;
        }
        if fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0) > 1024 {
            return Some(path);
        }
    }
    None
}

fn prune_stream_cache(paths: &Paths) {
    let Ok(entries) = fs::read_dir(&paths.streams) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf, u64)> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let partial = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext, "part" | "ytdl"));
        if partial {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        files.push((modified, path, meta.len()));
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    const MAX_FILES: usize = 80;
    const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
    let mut kept_bytes = 0u64;
    for (index, (_, path, size)) in files.iter().enumerate() {
        if index < MAX_FILES && kept_bytes.saturating_add(*size) <= MAX_BYTES {
            kept_bytes += *size;
        } else {
            let _ = fs::remove_file(path);
        }
    }
}

// ---------- motor InnerTube y extractor MP4->M4A puro en Rust ----------

const INNERTUBE_WEB_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const INNERTUBE_ANDROID_UA: &str =
    "com.google.android.youtube/20.10.38 (Linux; U; Android 15) gzip";
const MAX_INNERTUBE_DOWNLOAD_BYTES: usize = 200 * 1024 * 1024;

static STREAM_CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();

fn stream_http_client() -> Result<&'static reqwest::blocking::Client, String> {
    STREAM_CLIENT
        .get_or_init(|| {
            crate::net::blocking_client_builder()
                .timeout(Duration::from_secs(120))
                .connect_timeout(Duration::from_secs(15))
                .user_agent(INNERTUBE_ANDROID_UA)
                .build()
                .map_err(|error| format!("No se pudo preparar la descarga de audio: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn web_client_context() -> Value {
    json!({
        "client": {
            "clientName": "WEB",
            "clientVersion": "2.20250101.00.00",
            "hl": "en",
            "gl": "US"
        }
    })
}

fn remix_client_context() -> Value {
    json!({
        "client": {
            "clientName": "WEB_REMIX",
            "clientVersion": "1.20250101.01.00",
            "hl": "en",
            "gl": "US"
        }
    })
}

fn android_client_context() -> Value {
    json!({
        "client": {
            "clientName": "ANDROID",
            "clientVersion": "20.10.38",
            "androidSdkVersion": 35,
            "hl": "en",
            "gl": "US"
        }
    })
}

fn innertube_post(url: &str, origin: &str, user_agent: &str, body: Value) -> Result<Value, String> {
    let client = crate::net::blocking_client()?;
    let response = client
        .post(url)
        .header("User-Agent", user_agent)
        .header("Origin", origin)
        .header("Referer", format!("{origin}/"))
        .json(&body)
        .send()
        .map_err(|error| format!("No se pudo conectar con YouTube: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "YouTube respondió con estado HTTP {}.",
            response.status().as_u16()
        ));
    }
    response
        .json::<Value>()
        .map_err(|_| "YouTube devolvió una respuesta JSON no válida.".to_string())
}

fn collect_key<'a>(
    value: &'a Value,
    target_key: &str,
    limit: usize,
    depth: usize,
    out: &mut Vec<&'a Value>,
) {
    if depth > 48 || out.len() >= limit {
        return;
    }
    match value {
        Value::Object(map) => {
            if let Some(found) = map.get(target_key) {
                out.push(found);
                if out.len() >= limit {
                    return;
                }
            }
            for child in map.values() {
                collect_key(child, target_key, limit, depth + 1, out);
                if out.len() >= limit {
                    return;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_key(item, target_key, limit, depth + 1, out);
                if out.len() >= limit {
                    return;
                }
            }
        }
        _ => {}
    }
}

fn runs_text(value: &Value) -> String {
    if let Some(simple) = value.get("simpleText").and_then(Value::as_str) {
        return simple.trim().to_string();
    }
    let Some(runs) = value.get("runs").and_then(Value::as_array) else {
        return String::new();
    };
    let mut joined = String::new();
    for run in runs {
        if let Some(part) = run.get("text").and_then(Value::as_str) {
            joined.push_str(part);
        }
    }
    joined.trim().to_string()
}

fn parse_duration_text(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.contains(':') {
        return 0.0;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return 0.0;
    }
    let mut total = 0u64;
    for part in parts {
        let Ok(n) = part.trim().parse::<u64>() else {
            return 0.0;
        };
        total = total.saturating_mul(60).saturating_add(n);
    }
    total as f64
}

fn extract_ytm_artist_and_duration(item: &Value) -> (String, f64) {
    let mut duration = 0.0;
    if let Some(fixed) = item.get("fixedColumns").and_then(Value::as_array) {
        for col in fixed {
            if let Some(text) = col
                .get("musicResponsiveListItemFixedColumnRenderer")
                .and_then(|r| r.get("text"))
            {
                let d = parse_duration_text(&runs_text(text));
                if d > 0.0 {
                    duration = d;
                    break;
                }
            }
        }
    }
    let mut artists: Vec<String> = Vec::new();
    if let Some(flex) = item.get("flexColumns").and_then(Value::as_array) {
        if let Some(col1) = flex
            .get(1)
            .and_then(|c| c.get("musicResponsiveListItemFlexColumnRenderer"))
            .and_then(|r| r.get("text"))
            .and_then(|t| t.get("runs"))
            .and_then(Value::as_array)
        {
            for run in col1 {
                let text = run.get("text").and_then(Value::as_str).unwrap_or("").trim();
                if text.is_empty() || text == "•" || text == "&" || text == "," {
                    continue;
                }
                let parsed_dur = parse_duration_text(text);
                if parsed_dur > 0.0 {
                    if duration <= 0.0 {
                        duration = parsed_dur;
                    }
                    continue;
                }
                let lower = text.to_ascii_lowercase();
                if lower.ends_with(" plays")
                    || lower.ends_with(" views")
                    || lower.ends_with(" reproducciones")
                    || lower.ends_with(" vistas")
                    || lower == "song"
                    || lower == "canción"
                    || lower == "video"
                {
                    continue;
                }
                let has_nav = run.get("navigationEndpoint").is_some();
                if (artists.is_empty() || has_nav)
                    && !artists.iter().any(|existing| existing == text)
                {
                    artists.push(text.to_string());
                }
            }
        }
    }
    let channel = if artists.len() >= 2 && duration > 0.0 {
        // El último campo suele ser el álbum si también venía la duración detrás;
        // conservar solo el primer artista cuando hay duda evita contaminar búsquedas.
        artists[0].clone()
    } else {
        artists.into_iter().next().unwrap_or_default()
    };
    (channel, duration)
}

fn parse_web_search_value(value: &Value, count: usize) -> Vec<MatchCandidate> {
    let mut renderers = Vec::new();
    collect_key(
        value,
        "videoRenderer",
        count.saturating_mul(2),
        0,
        &mut renderers,
    );
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in renderers {
        if out.len() >= count {
            break;
        }
        let vid = item
            .get("videoId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !is_video_id(vid) || !seen.insert(vid.to_string()) {
            continue;
        }
        let title = item.get("title").map(runs_text).unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let channel = item
            .get("ownerText")
            .or_else(|| item.get("longBylineText"))
            .or_else(|| item.get("shortBylineText"))
            .map(runs_text)
            .unwrap_or_default();
        let duration = item
            .get("lengthText")
            .map(|lt| parse_duration_text(&runs_text(lt)))
            .unwrap_or(0.0);
        out.push(MatchCandidate {
            url: format!("https://www.youtube.com/watch?v={vid}"),
            title,
            channel,
            duration,
            score: 0,
            video_id: vid.to_string(),
            thumbnail: thumbnail_url(vid),
        });
    }
    out
}

fn extract_ytm_item_video_id(item: &Value) -> Option<String> {
    let candidates = [
        item.get("playlistItemData").and_then(|d| d.get("videoId")),
        item.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId"),
        item.pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0/navigationEndpoint/watchEndpoint/videoId"),
        item.pointer("/navigationEndpoint/watchEndpoint/videoId"),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Some(vid) = candidate.as_str().map(str::trim) {
            if is_video_id(vid) {
                return Some(vid.to_string());
            }
        }
    }
    None
}

fn parse_music_search_value(value: &Value, count: usize) -> Vec<MatchCandidate> {
    let mut renderers = Vec::new();
    collect_key(
        value,
        "musicResponsiveListItemRenderer",
        count.saturating_mul(2),
        0,
        &mut renderers,
    );
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in renderers {
        if out.len() >= count {
            break;
        }
        let Some(vid) = extract_ytm_item_video_id(item) else {
            continue;
        };
        if !seen.insert(vid.clone()) {
            continue;
        }
        let title = item
            .pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text")
            .map(runs_text)
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let (channel, duration) = extract_ytm_artist_and_duration(item);
        out.push(MatchCandidate {
            url: format!("https://www.youtube.com/watch?v={vid}"),
            title,
            channel,
            duration,
            score: 0,
            video_id: vid.clone(),
            thumbnail: thumbnail_url(&vid),
        });
    }
    out
}

fn innertube_web_search(query: &str, count: usize) -> Result<Vec<MatchCandidate>, String> {
    let value = innertube_post(
        "https://www.youtube.com/youtubei/v1/search?prettyPrint=false",
        "https://www.youtube.com",
        INNERTUBE_WEB_UA,
        json!({
            "context": web_client_context(),
            "query": query,
        }),
    )?;
    Ok(parse_web_search_value(&value, count))
}

fn innertube_music_search(query: &str, count: usize) -> Result<Vec<MatchCandidate>, String> {
    let value = innertube_post(
        "https://music.youtube.com/youtubei/v1/search?prettyPrint=false",
        "https://music.youtube.com",
        INNERTUBE_WEB_UA,
        json!({
            "context": remix_client_context(),
            "query": query,
            "params": MUSIC_SONGS_FILTER_RAW,
        }),
    )?;
    Ok(parse_music_search_value(&value, count))
}

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key && !v.trim().is_empty() {
            return Some(paths::percent_decode(v.trim()));
        }
    }
    None
}

fn extract_playlist_title(value: &Value) -> String {
    let pointers = [
        "/header/musicResponsiveHeaderRenderer/title",
        "/header/musicDetailHeaderRenderer/title",
        "/header/musicEditablePlaylistDetailHeaderRenderer/header/musicDetailHeaderRenderer/title",
        "/metadata/playlistMetadataRenderer/title",
        "/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicPlaylistShelfRenderer/title",
        "/header/playlistHeaderRenderer/title",
    ];
    for ptr in pointers {
        if let Some(node) = value.pointer(ptr) {
            let text = if let Some(s) = node.as_str() {
                s.trim().to_string()
            } else {
                runs_text(node)
            };
            if !text.is_empty() {
                return text;
            }
        }
    }
    let mut header_titles = Vec::new();
    collect_key(
        value,
        "musicResponsiveHeaderRenderer",
        1,
        0,
        &mut header_titles,
    );
    if let Some(hdr) = header_titles.first() {
        if let Some(t) = hdr.get("title") {
            let s = runs_text(t);
            if !s.is_empty() {
                return s;
            }
        }
    }
    "Playlist de YouTube".into()
}

fn push_imported_track(
    tracks: &mut Vec<ImportedTrack>,
    seen: &mut HashSet<String>,
    video_id: String,
    raw_title: String,
    raw_channel: String,
    duration: f64,
) {
    let raw_title = raw_title.trim().to_string();
    if raw_title.is_empty()
        || raw_title == "[Private video]"
        || raw_title == "[Deleted video]"
        || !is_video_id(&video_id)
        || !seen.insert(video_id.clone())
    {
        return;
    }
    let (title, artist) = split_title_artist(&raw_title, &raw_channel);
    tracks.push(ImportedTrack {
        id: String::new(),
        title,
        artist,
        album: String::new(),
        duration,
        uri: format!("https://www.youtube.com/watch?v={video_id}"),
        cover: thumbnail_url(&video_id),
        ..Default::default()
    });
}

fn parse_innertube_playlist_page(
    value: &Value,
    tracks: &mut Vec<ImportedTrack>,
    seen: &mut HashSet<String>,
) -> Option<String> {
    let mut shelves = Vec::new();
    collect_key(value, "musicPlaylistShelfRenderer", 2, 0, &mut shelves);
    if shelves.is_empty() {
        collect_key(value, "musicShelfRenderer", 2, 0, &mut shelves);
    }
    let search_scope: &Value = shelves.first().copied().unwrap_or(value);

    let mut ytm_items = Vec::new();
    collect_key(
        search_scope,
        "musicResponsiveListItemRenderer",
        500,
        0,
        &mut ytm_items,
    );
    for item in ytm_items {
        if tracks.len() >= 500 {
            break;
        }
        let Some(vid) = extract_ytm_item_video_id(item) else {
            continue;
        };
        let raw_title = item
            .pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text")
            .map(runs_text)
            .unwrap_or_default();
        let (channel, duration) = extract_ytm_artist_and_duration(item);
        push_imported_track(tracks, seen, vid, raw_title, channel, duration);
    }

    if tracks.is_empty() || shelves.is_empty() {
        let mut yt_items = Vec::new();
        collect_key(value, "playlistVideoRenderer", 500, 0, &mut yt_items);
        for item in yt_items {
            if tracks.len() >= 500 {
                break;
            }
            let vid = item
                .get("videoId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let raw_title = item.get("title").map(runs_text).unwrap_or_default();
            let channel = item
                .get("shortBylineText")
                .or_else(|| item.get("longBylineText"))
                .map(runs_text)
                .unwrap_or_default();
            let duration = item
                .get("lengthSeconds")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|d| *d > 0.0)
                .unwrap_or_else(|| {
                    item.get("lengthText")
                        .map(|lt| parse_duration_text(&runs_text(lt)))
                        .unwrap_or(0.0)
                });
            push_imported_track(tracks, seen, vid, raw_title, channel, duration);
        }

        let mut mix_items = Vec::new();
        collect_key(value, "playlistPanelVideoRenderer", 500, 0, &mut mix_items);
        for item in mix_items {
            if tracks.len() >= 500 {
                break;
            }
            let vid = item
                .get("videoId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let raw_title = item.get("title").map(runs_text).unwrap_or_default();
            let raw_byline = item
                .get("longBylineText")
                .or_else(|| item.get("shortBylineText"))
                .map(runs_text)
                .unwrap_or_default();
            let channel = raw_byline
                .split("•")
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            let duration = item
                .get("lengthText")
                .map(|lt| parse_duration_text(&runs_text(lt)))
                .unwrap_or(0.0);
            push_imported_track(tracks, seen, vid, raw_title, channel, duration);
        }
    }

    let mut conts = Vec::new();
    collect_key(search_scope, "continuationCommand", 1, 0, &mut conts);
    if conts.is_empty() && !shelves.is_empty() {
        collect_key(value, "continuationCommand", 1, 0, &mut conts);
    }
    conts
        .first()
        .and_then(|c| c.get("token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

fn innertube_playlist(url: &str) -> Result<(String, Vec<ImportedTrack>), String> {
    let list_id = extract_query_param(url, "list");
    let single_vid = video_id(url);

    if let Some(list_id) = list_id {
        let mut tracks = Vec::new();
        let mut seen = HashSet::new();
        let mut title = String::new();

        if list_id.starts_with("RD") {
            let mut body = json!({
                "context": remix_client_context(),
                "playlistId": list_id,
            });
            if let Some(vid) = single_vid.as_ref() {
                body["videoId"] = Value::String(vid.clone());
            }
            let value = innertube_post(
                "https://music.youtube.com/youtubei/v1/next?prettyPrint=false",
                "https://music.youtube.com",
                INNERTUBE_WEB_UA,
                body,
            )?;
            let mut pls = Vec::new();
            collect_key(&value, "playlistPanelRenderer", 1, 0, &mut pls);
            if let Some(pl) = pls.first() {
                if let Some(t) = pl.get("title").and_then(Value::as_str) {
                    if !t.trim().is_empty() {
                        title = t.trim().to_string();
                    }
                }
            }
            parse_innertube_playlist_page(&value, &mut tracks, &mut seen);
        } else {
            let browse_id = if list_id.starts_with("VL") {
                list_id.clone()
            } else {
                format!("VL{list_id}")
            };
            let first = innertube_post(
                "https://music.youtube.com/youtubei/v1/browse?prettyPrint=false",
                "https://music.youtube.com",
                INNERTUBE_WEB_UA,
                json!({
                    "context": remix_client_context(),
                    "browseId": browse_id,
                }),
            )?;
            title = extract_playlist_title(&first);
            let mut next_token = parse_innertube_playlist_page(&first, &mut tracks, &mut seen);
            for _ in 0..4 {
                let Some(token) = next_token.take() else {
                    break;
                };
                if tracks.len() >= 500 {
                    break;
                }
                let Ok(page) = innertube_post(
                    "https://music.youtube.com/youtubei/v1/browse?prettyPrint=false",
                    "https://music.youtube.com",
                    INNERTUBE_WEB_UA,
                    json!({
                        "context": remix_client_context(),
                        "continuation": token,
                    }),
                ) else {
                    break;
                };
                next_token = parse_innertube_playlist_page(&page, &mut tracks, &mut seen);
            }
            if tracks.is_empty() {
                if let Ok(web_page) = innertube_post(
                    "https://www.youtube.com/youtubei/v1/browse?prettyPrint=false",
                    "https://www.youtube.com",
                    INNERTUBE_WEB_UA,
                    json!({
                        "context": web_client_context(),
                        "browseId": browse_id,
                    }),
                ) {
                    if title.is_empty() || title == "Playlist de YouTube" {
                        title = extract_playlist_title(&web_page);
                    }
                    parse_innertube_playlist_page(&web_page, &mut tracks, &mut seen);
                }
            }
        }

        if tracks.is_empty() {
            return Err("La playlist de YouTube no contiene pistas visibles o es privada.".into());
        }
        if title.is_empty() {
            title = "Playlist de YouTube".into();
        }
        return Ok((title, tracks));
    }

    if let Some(vid) = single_vid {
        let info = innertube_player_android(&vid)?;
        let title = if info.title.is_empty() {
            "Vídeo de YouTube".to_string()
        } else {
            info.title.clone()
        };
        let (clean_title, artist) = split_title_artist(&title, &info.author);
        return Ok((
            clean_title.clone(),
            vec![ImportedTrack {
                id: String::new(),
                title: clean_title,
                artist,
                album: String::new(),
                duration: info.duration,
                uri: format!("https://www.youtube.com/watch?v={vid}"),
                cover: thumbnail_url(&vid),
                ..Default::default()
            }],
        ));
    }

    Err("No se reconoció ninguna playlist ni vídeo en ese enlace de YouTube.".into())
}

struct AndroidPlayerFormat {
    stream_url: String,
    duration: f64,
    title: String,
    author: String,
    is_mp4: bool,
}

fn innertube_player_android(video_id: &str) -> Result<AndroidPlayerFormat, String> {
    let value = innertube_post(
        "https://www.youtube.com/youtubei/v1/player?prettyPrint=false",
        "https://www.youtube.com",
        INNERTUBE_ANDROID_UA,
        json!({
            "context": android_client_context(),
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true,
        }),
    )?;
    let status = value
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("");
    if status != "OK" {
        let reason = value
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .unwrap_or("reproducción restringida");
        return Err(format!("No se pudo abrir esta pista en YouTube: {reason}"));
    }

    let title = value
        .pointer("/videoDetails/title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let author = value
        .pointer("/videoDetails/author")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut duration = value
        .pointer("/videoDetails/lengthSeconds")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|d| *d > 0.0)
        .unwrap_or(0.0);

    let formats = value
        .pointer("/streamingData/formats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    let chosen = formats
        .clone()
        .find(|f| f.get("itag").and_then(Value::as_u64) == Some(18) && f.get("url").is_some())
        .or_else(|| formats.clone().find(|f| f.get("url").is_some()))
        .ok_or_else(|| "YouTube no devolvió una pista de audio directa compatible.".to_string())?;

    if let Some(ms) = chosen
        .get("approxDurationMs")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())
    {
        if ms > 0.0 {
            duration = ms / 1000.0;
        }
    }
    let stream_url = chosen
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if stream_url.is_empty() {
        return Err("La pista seleccionada no tiene enlace directo de streaming.".into());
    }
    let mime = chosen.get("mimeType").and_then(Value::as_str).unwrap_or("");
    let is_mp4 = mime.contains("mp4");
    Ok(AndroidPlayerFormat {
        stream_url,
        duration,
        title,
        author,
        is_mp4,
    })
}

fn download_stream_bytes(url: &str) -> Result<Vec<u8>, String> {
    let client = stream_http_client()?;
    let mut response = client
        .get(url)
        .header("User-Agent", INNERTUBE_ANDROID_UA)
        .send()
        .map_err(|error| format!("No se pudo descargar el audio: {error}"))?;
    if response.status().as_u16() == 403 {
        response = client
            .get(url)
            .header("User-Agent", INNERTUBE_ANDROID_UA)
            .header("Range", "bytes=0-")
            .send()
            .map_err(|error| format!("No se pudo reintentar la descarga: {error}"))?;
    }
    if !response.status().is_success() {
        return Err(format!(
            "El servidor de audio respondió con HTTP {}.",
            response.status().as_u16()
        ));
    }
    if let Some(len) = response.content_length() {
        if len as usize > MAX_INNERTUBE_DOWNLOAD_BYTES {
            return Err("El archivo de streaming supera el límite seguro de tamaño.".into());
        }
    }
    let bytes = response
        .bytes()
        .map_err(|error| format!("Error leyendo el flujo de audio: {error}"))?;
    if bytes.len() <= 2048 {
        return Err("El flujo descargado estaba vacío o dañado.".into());
    }
    if bytes.len() > MAX_INNERTUBE_DOWNLOAD_BYTES {
        return Err("El archivo de streaming supera el límite seguro de tamaño.".into());
    }
    Ok(bytes.to_vec())
}

fn write_atomic_audio_file(target: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut part_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("audio")
        .to_string();
    part_name.push_str(".part");
    let part = target.with_file_name(part_name);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&part)?;
        file.write_all(data)?;
        file.flush()?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = fs::remove_file(&part);
        return Err(format!("No se pudo guardar el audio en caché: {error}"));
    }
    if let Err(error) = fs::rename(&part, target) {
        let _ = fs::remove_file(&part);
        return Err(format!("No se pudo finalizar el archivo de audio: {error}"));
    }
    Ok(())
}

fn save_best_audio_bytes(
    bytes: &[u8],
    is_mp4: bool,
    dir: &Path,
    stem: &str,
) -> Result<PathBuf, String> {
    if is_mp4 {
        match extract_mp4_audio_bytes(bytes) {
            Ok(m4a) => {
                let target = dir.join(format!("{stem}.m4a"));
                write_atomic_audio_file(&target, &m4a)?;
                return Ok(target);
            }
            Err(Mp4StripError::AlreadyAudioOnly) => {
                let target = dir.join(format!("{stem}.m4a"));
                write_atomic_audio_file(&target, bytes)?;
                return Ok(target);
            }
            Err(Mp4StripError::Unsupported) => {
                let target = dir.join(format!("{stem}.mp4"));
                write_atomic_audio_file(&target, bytes)?;
                return Ok(target);
            }
        }
    }
    let target = dir.join(format!("{stem}.m4a"));
    write_atomic_audio_file(&target, bytes)?;
    Ok(target)
}

fn innertube_fetch_audio_to_streams(
    paths: &Paths,
    id: &str,
    cover: &str,
    url: &str,
) -> Result<PreparedStream, String> {
    let vid = video_id(url)
        .ok_or_else(|| "No se encontró el identificador del vídeo para streamearlo.".to_string())?;
    let info = innertube_player_android(&vid)?;
    let bytes = download_stream_bytes(&info.stream_url)?;
    let path = save_best_audio_bytes(&bytes, info.is_mp4, &paths.streams, id)?;
    Ok(PreparedStream {
        path,
        duration: info.duration,
        video_id: id.to_string(),
        url: url.to_string(),
        cover: cover.to_string(),
    })
}

fn safe_download_stem(title: &str, id: &str) -> String {
    let mut clean = String::new();
    for ch in title.trim().chars().take(75) {
        if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            clean.push('-');
        } else {
            clean.push(ch);
        }
    }
    let clean = clean.trim_matches(|ch: char| ch.is_whitespace() || ch == '.');
    if clean.is_empty() {
        format!("Davusic [{id}]")
    } else {
        format!("{clean} [{id}]")
    }
}

fn innertube_download_to_dir(request: &DownloadRequest, dir: &Path) -> Result<PathBuf, String> {
    let vid = video_id(&request.url).ok_or_else(|| {
        "Solo se pueden descargar enlaces válidos de YouTube sin yt-dlp.".to_string()
    })?;
    let info = innertube_player_android(&vid)?;
    let bytes = download_stream_bytes(&info.stream_url)?;
    let stem = safe_download_stem(&request.title, &vid);
    save_best_audio_bytes(&bytes, info.is_mp4, dir, &stem)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mp4StripError {
    AlreadyAudioOnly,
    Unsupported,
}

#[derive(Clone, Copy)]
struct Mp4Box {
    kind: [u8; 4],
    box_start: usize,
    content_start: usize,
    box_end: usize,
}

fn next_mp4_box(buf: &[u8], pos: usize, limit: usize) -> Option<Mp4Box> {
    if pos.checked_add(8)? > limit || limit > buf.len() {
        return None;
    }
    let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as u64;
    let kind = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
    let (size, hdr) = match size32 {
        0 => ((limit - pos) as u64, 8usize),
        1 => {
            if pos.checked_add(16)? > limit {
                return None;
            }
            let ext = u64::from_be_bytes([
                buf[pos + 8],
                buf[pos + 9],
                buf[pos + 10],
                buf[pos + 11],
                buf[pos + 12],
                buf[pos + 13],
                buf[pos + 14],
                buf[pos + 15],
            ]);
            (ext, 16usize)
        }
        other => (other, 8usize),
    };
    let size_usize = usize::try_from(size).ok()?;
    if size_usize < hdr {
        return None;
    }
    let box_end = pos.checked_add(size_usize)?;
    if box_end > limit {
        return None;
    }
    Some(Mp4Box {
        kind,
        box_start: pos,
        content_start: pos + hdr,
        box_end,
    })
}

fn find_mp4_box(buf: &[u8], start: usize, end: usize, kind: &[u8; 4]) -> Option<Mp4Box> {
    let mut pos = start;
    while pos < end {
        let bx = next_mp4_box(buf, pos, end)?;
        if &bx.kind == kind {
            return Some(bx);
        }
        pos = bx.box_end;
    }
    None
}

fn read_be_u32(buf: &[u8], off: usize) -> Option<u32> {
    let slice = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_be_u64(buf: &[u8], off: usize) -> Option<u64> {
    let slice = buf.get(off..off.checked_add(8)?)?;
    Some(u64::from_be_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// Extrae únicamente la pista de audio (`soun`) de un contenedor MP4 muxado (como itag 18)
/// generando un M4A puro sin vídeo y con offsets `stco`/`co64` recalculados.
fn extract_mp4_audio_bytes(buf: &[u8]) -> Result<Vec<u8>, Mp4StripError> {
    let ftyp = find_mp4_box(buf, 0, buf.len(), b"ftyp").ok_or(Mp4StripError::Unsupported)?;
    let moov = find_mp4_box(buf, 0, buf.len(), b"moov").ok_or(Mp4StripError::Unsupported)?;

    let mut mvhd: Option<Mp4Box> = None;
    let mut soun_trak: Option<Mp4Box> = None;
    let mut trak_count = 0usize;

    let mut pos = moov.content_start;
    while pos < moov.box_end {
        let bx = next_mp4_box(buf, pos, moov.box_end).ok_or(Mp4StripError::Unsupported)?;
        if &bx.kind == b"mvhd" {
            mvhd = Some(bx);
        } else if &bx.kind == b"trak" {
            trak_count += 1;
            if let Some(mdia) = find_mp4_box(buf, bx.content_start, bx.box_end, b"mdia") {
                if let Some(hdlr) = find_mp4_box(buf, mdia.content_start, mdia.box_end, b"hdlr") {
                    if buf.get(hdlr.content_start + 8..hdlr.content_start + 12) == Some(b"soun")
                        && soun_trak.is_none()
                    {
                        soun_trak = Some(bx);
                    }
                }
            }
        }
        pos = bx.box_end;
    }

    let soun = soun_trak.ok_or(Mp4StripError::Unsupported)?;
    if trak_count == 1 {
        return Err(Mp4StripError::AlreadyAudioOnly);
    }
    let mvhd = mvhd.ok_or(Mp4StripError::Unsupported)?;

    let mdia = find_mp4_box(buf, soun.content_start, soun.box_end, b"mdia")
        .ok_or(Mp4StripError::Unsupported)?;
    let minf = find_mp4_box(buf, mdia.content_start, mdia.box_end, b"minf")
        .ok_or(Mp4StripError::Unsupported)?;
    let stbl = find_mp4_box(buf, minf.content_start, minf.box_end, b"stbl")
        .ok_or(Mp4StripError::Unsupported)?;

    let stsz = find_mp4_box(buf, stbl.content_start, stbl.box_end, b"stsz")
        .ok_or(Mp4StripError::Unsupported)?;
    let stsc = find_mp4_box(buf, stbl.content_start, stbl.box_end, b"stsc")
        .ok_or(Mp4StripError::Unsupported)?;
    let stco = find_mp4_box(buf, stbl.content_start, stbl.box_end, b"stco");
    let co64 = find_mp4_box(buf, stbl.content_start, stbl.box_end, b"co64");

    let uniform_sample_size =
        read_be_u32(buf, stsz.content_start + 4).ok_or(Mp4StripError::Unsupported)?;
    let sample_count =
        read_be_u32(buf, stsz.content_start + 8).ok_or(Mp4StripError::Unsupported)? as usize;
    let mut sample_sizes = Vec::with_capacity(sample_count);
    if uniform_sample_size != 0 {
        sample_sizes.resize(sample_count, uniform_sample_size as usize);
    } else {
        for i in 0..sample_count {
            let sz = read_be_u32(buf, stsz.content_start + 12 + i * 4)
                .ok_or(Mp4StripError::Unsupported)?;
            sample_sizes.push(sz as usize);
        }
    }

    let stsc_count =
        read_be_u32(buf, stsc.content_start + 4).ok_or(Mp4StripError::Unsupported)? as usize;
    if stsc_count == 0 {
        return Err(Mp4StripError::Unsupported);
    }
    let mut stsc_entries = Vec::with_capacity(stsc_count);
    for i in 0..stsc_count {
        let base = stsc.content_start + 8 + i * 12;
        let first_chunk = read_be_u32(buf, base).ok_or(Mp4StripError::Unsupported)?;
        let samples_per_chunk = read_be_u32(buf, base + 4).ok_or(Mp4StripError::Unsupported)?;
        stsc_entries.push((first_chunk, samples_per_chunk as usize));
    }

    let (chunk_table, is_co64, chunk_offsets) = if let Some(stco_box) = stco {
        let count = read_be_u32(buf, stco_box.content_start + 4)
            .ok_or(Mp4StripError::Unsupported)? as usize;
        let mut offs = Vec::with_capacity(count);
        for i in 0..count {
            let off = read_be_u32(buf, stco_box.content_start + 8 + i * 4)
                .ok_or(Mp4StripError::Unsupported)?;
            offs.push(off as usize);
        }
        (stco_box, false, offs)
    } else if let Some(co64_box) = co64 {
        let count = read_be_u32(buf, co64_box.content_start + 4)
            .ok_or(Mp4StripError::Unsupported)? as usize;
        let mut offs = Vec::with_capacity(count);
        for i in 0..count {
            let off = read_be_u64(buf, co64_box.content_start + 8 + i * 8)
                .ok_or(Mp4StripError::Unsupported)?;
            offs.push(usize::try_from(off).map_err(|_| Mp4StripError::Unsupported)?);
        }
        (co64_box, true, offs)
    } else {
        return Err(Mp4StripError::Unsupported);
    };

    let mut chunks: Vec<(usize, usize)> = Vec::with_capacity(chunk_offsets.len());
    let mut sample_idx = 0usize;
    let mut total_audio_bytes = 0usize;
    let mut stsc_cursor = 0usize;
    for (ci, &orig_off) in chunk_offsets.iter().enumerate() {
        let chunk_num = (ci + 1) as u32;
        while stsc_cursor + 1 < stsc_entries.len() && chunk_num >= stsc_entries[stsc_cursor + 1].0 {
            stsc_cursor += 1;
        }
        let spc = stsc_entries[stsc_cursor].1;
        let next_idx = sample_idx
            .checked_add(spc)
            .ok_or(Mp4StripError::Unsupported)?;
        if next_idx > sample_sizes.len() {
            return Err(Mp4StripError::Unsupported);
        }
        let chunk_bytes: usize = sample_sizes[sample_idx..next_idx].iter().sum();
        sample_idx = next_idx;
        let chunk_end = orig_off
            .checked_add(chunk_bytes)
            .ok_or(Mp4StripError::Unsupported)?;
        if chunk_end > buf.len() {
            return Err(Mp4StripError::Unsupported);
        }
        total_audio_bytes = total_audio_bytes
            .checked_add(chunk_bytes)
            .ok_or(Mp4StripError::Unsupported)?;
        chunks.push((orig_off, chunk_bytes));
    }
    if sample_idx != sample_count || total_audio_bytes == 0 {
        return Err(Mp4StripError::Unsupported);
    }

    let ftyp_slice = &buf[ftyp.box_start..ftyp.box_end];
    let mvhd_slice = &buf[mvhd.box_start..mvhd.box_end];
    let soun_len = soun.box_end - soun.box_start;
    let new_moov_size = 8usize
        .checked_add(mvhd_slice.len())
        .and_then(|v| v.checked_add(soun_len))
        .ok_or(Mp4StripError::Unsupported)?;
    let new_mdat_size = 8usize
        .checked_add(total_audio_bytes)
        .ok_or(Mp4StripError::Unsupported)?;
    let new_moov_u32 = u32::try_from(new_moov_size).map_err(|_| Mp4StripError::Unsupported)?;
    let new_mdat_u32 = u32::try_from(new_mdat_size).map_err(|_| Mp4StripError::Unsupported)?;

    let new_mdat_data_start = ftyp_slice
        .len()
        .checked_add(new_moov_size)
        .and_then(|v| v.checked_add(8))
        .ok_or(Mp4StripError::Unsupported)?;

    let mut trak_bytes = buf[soun.box_start..soun.box_end].to_vec();
    let table_rel = chunk_table.content_start - soun.box_start + 8;
    let mut write_off = new_mdat_data_start;
    for (i, &(_, chunk_len)) in chunks.iter().enumerate() {
        if is_co64 {
            let slot = table_rel + i * 8;
            let bytes = (write_off as u64).to_be_bytes();
            trak_bytes
                .get_mut(slot..slot + 8)
                .ok_or(Mp4StripError::Unsupported)?
                .copy_from_slice(&bytes);
        } else {
            let off_u32 = u32::try_from(write_off).map_err(|_| Mp4StripError::Unsupported)?;
            let slot = table_rel + i * 4;
            trak_bytes
                .get_mut(slot..slot + 4)
                .ok_or(Mp4StripError::Unsupported)?
                .copy_from_slice(&off_u32.to_be_bytes());
        }
        write_off += chunk_len;
    }

    let total_out = ftyp_slice.len() + new_moov_size + new_mdat_size;
    let mut out = Vec::with_capacity(total_out);
    out.extend_from_slice(ftyp_slice);
    out.extend_from_slice(&new_moov_u32.to_be_bytes());
    out.extend_from_slice(b"moov");
    out.extend_from_slice(mvhd_slice);
    out.extend_from_slice(&trak_bytes);
    out.extend_from_slice(&new_mdat_u32.to_be_bytes());
    out.extend_from_slice(b"mdat");
    for (orig_off, chunk_len) in chunks {
        out.extend_from_slice(&buf[orig_off..orig_off + chunk_len]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_youtube_ids_from_common_urls() {
        assert_eq!(video_id("dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(
            video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=abc").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            video_id("https://youtu.be/dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            video_id("https://music.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            video_id("https://www.youtube.com/shorts/dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert!(video_id("spotify:track:4iV5W9uYEdYUVa79Axb7Rh").is_none());
        assert_eq!(
            canonical_watch_url("dQw4w9WgXcQ").as_deref(),
            Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
        );
    }

    fn candidate(title: &str, channel: &str, duration: f64) -> MatchCandidate {
        MatchCandidate {
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            title: title.into(),
            channel: channel.into(),
            duration,
            score: 0,
            video_id: "dQw4w9WgXcQ".into(),
            thumbnail: String::new(),
        }
    }

    #[test]
    fn spotify_links_are_metadata_not_audio() {
        assert!(is_metadata_only(
            "https://open.spotify.com/track/4iV5W9uYEdYUVa79Axb7Rh"
        ));
        assert!(is_metadata_only("spotify:track:4iV5W9uYEdYUVa79Axb7Rh"));
        assert!(!is_metadata_only(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));
        assert!(!is_metadata_only("https://example.test/bajamar.mp3"));
    }

    #[test]
    fn spotify_edition_suffix_does_not_break_title_match() {
        let official = candidate("Heroes (2017 Remaster)", "David Bowie", 371.0);
        let score = score_candidate(&official, "Heroes - 2017 Remaster", "David Bowie", 371.0);
        assert!(score >= 80, "puntuación inesperada: {score}");
    }

    #[test]
    fn penalties_match_whole_words_only() {
        let alive = candidate("Alive", "Pearl Jam", 341.0);
        let live = candidate("Alive (Live at Wembley)", "Pearl Jam", 341.0);
        let studio = score_candidate(&alive, "Alive", "Pearl Jam", 341.0);
        let concert = score_candidate(&live, "Alive", "Pearl Jam", 341.0);
        assert!(studio > concert);
        assert_eq!(studio, 42 + 26 + 20);
    }

    #[test]
    fn verified_video_beats_wrong_length_video() {
        let right = candidate("ROSALÍA - MALAMENTE", "ROSALÍA", 150.0);
        let skit = candidate("ROSALÍA - MALAMENTE (Cap.1: Augurio)", "ROSALÍA", 169.0);
        let a = score_candidate(&right, "MALAMENTE - Cap.1: Augurio", "ROSALÍA", 150.0);
        let b = score_candidate(&skit, "MALAMENTE - Cap.1: Augurio", "ROSALÍA", 150.0);
        assert!(a > b);
    }

    #[test]
    fn collaborations_match_the_first_artist_channel() {
        assert_eq!(primary_artist("Lúa, Berta; Otro"), "Lúa");
        let song = candidate("Sal y miel", "Lúa", 0.0);
        assert!(score_candidate(&song, "Sal y miel", "Lúa, Berta", 0.0) >= 42 + 26);
    }

    #[test]
    fn unrequested_recordings_lose_to_the_plain_song() {
        let bbc = candidate("Pearl Jam - Alive (From the BBC)", "Pearl Jam", 339.0);
        let video = candidate("Pearl Jam - Alive (Official Video)", "Pearl Jam", 339.0);
        let a = score_candidate(&bbc, "Alive", "Pearl Jam", 341.0);
        let b = score_candidate(&video, "Alive", "Pearl Jam", 341.0);
        assert_eq!(b - a, 14);
        let remaster = candidate("Bohemian Rhapsody (Remastered 2011)", "Queen", 355.0);
        assert!(!has_unexpected_edition(
            &remaster.title,
            &padded_words("Bohemian Rhapsody - Remastered 2011 Queen")
        ));
    }

    #[test]
    fn match_keys_ignore_edition_and_extra_artists() {
        assert_eq!(
            match_key("Heroes - 2017 Remaster", "David Bowie, Queen"),
            match_key("Heroes", "David Bowie")
        );
        assert_ne!(
            match_key("Alive - Acoustic", "Pearl Jam"),
            match_key("Alive", "Pearl Jam")
        );
        assert_eq!(primary_artist("Lúa feat. Berta"), "Lúa");
    }

    #[test]
    fn parses_innertube_durations_and_search_payloads() {
        assert_eq!(parse_duration_text("4:13"), 253.0);
        assert_eq!(parse_duration_text("1:02:05"), 3725.0);
        assert_eq!(parse_duration_text(""), 0.0);

        let web_json = json!({
            "contents": {
                "twoColumnSearchResultsRenderer": {
                    "primaryContents": {
                        "sectionListRenderer": {
                            "contents": [{
                                "itemSectionRenderer": {
                                    "contents": [{
                                        "videoRenderer": {
                                            "videoId": "a5uQMwRMHcs",
                                            "title": { "runs": [{ "text": "Instant Crush" }] },
                                            "ownerText": { "runs": [{ "text": "Daft Punk" }] },
                                            "lengthText": { "simpleText": "5:40" }
                                        }
                                    }]
                                }
                            }]
                        }
                    }
                }
            }
        });
        let found = parse_web_search_value(&web_json, 5);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].video_id, "a5uQMwRMHcs");
        assert_eq!(found[0].channel, "Daft Punk");
        assert_eq!(found[0].duration, 340.0);

        let ytm_json = json!({
            "contents": {
                "tabbedSearchResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicShelfRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "khnokW3Mw24" },
                                                    "flexColumns": [
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "Instant Crush (feat. Julian Casablancas)" }] }
                                                            }
                                                        },
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [
                                                                    { "text": "Daft Punk", "navigationEndpoint": {} },
                                                                    { "text": " • " },
                                                                    { "text": "Random Access Memories", "navigationEndpoint": {} },
                                                                    { "text": " • " },
                                                                    { "text": "5:38" }
                                                                ] }
                                                            }
                                                        }
                                                    ]
                                                }
                                            }]
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });
        let music = parse_music_search_value(&ytm_json, 5);
        assert_eq!(music.len(), 1);
        assert_eq!(music[0].video_id, "khnokW3Mw24");
        assert_eq!(music[0].channel, "Daft Punk");
        assert_eq!(music[0].duration, 338.0);
    }

    #[test]
    fn parses_innertube_playlist_page() {
        let playlist_json = json!({
            "header": {
                "musicResponsiveHeaderRenderer": {
                    "title": { "runs": [{ "text": "Noche Electrónica" }] }
                }
            },
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "secondaryContents": {
                        "sectionListRenderer": {
                            "contents": [{
                                "musicPlaylistShelfRenderer": {
                                    "contents": [{
                                        "musicResponsiveListItemRenderer": {
                                            "playlistItemData": { "videoId": "dQw4w9WgXcQ" },
                                            "flexColumns": [
                                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Never Gonna Give You Up" }] } } },
                                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Rick Astley" }] } } }
                                            ],
                                            "fixedColumns": [
                                                { "musicResponsiveListItemFixedColumnRenderer": { "text": { "runs": [{ "text": "3:33" }] } } }
                                            ]
                                        }
                                    }]
                                }
                            }]
                        }
                    }
                }
            }
        });
        assert_eq!(extract_playlist_title(&playlist_json), "Noche Electrónica");
        let mut tracks = Vec::new();
        let mut seen = HashSet::new();
        parse_innertube_playlist_page(&playlist_json, &mut tracks, &mut seen);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Never Gonna Give You Up");
        assert_eq!(tracks[0].artist, "Rick Astley");
        assert_eq!(tracks[0].duration, 213.0);
    }

    fn make_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let total = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn strips_video_track_from_mp4_to_clean_m4a() {
        let ftyp = make_box(b"ftyp", b"mp42\0\0\0\0mp42isom");
        let mvhd = make_box(b"mvhd", &[0u8; 24]);

        // Pista de vídeo ficticia (`vide`) con 12 bytes de vídeo antes del audio.
        let mut vide_hdlr_payload = vec![0u8; 12];
        vide_hdlr_payload[8..12].copy_from_slice(b"vide");
        let vide_hdlr = make_box(b"hdlr", &vide_hdlr_payload);
        let vide_mdia = make_box(b"mdia", &vide_hdlr);
        let vide_trak = make_box(b"trak", &vide_mdia);

        // Pista de audio (`soun`) con 2 muestras en 2 chunks interleaved tras los 12 bytes de vídeo.
        let mut soun_hdlr_payload = vec![0u8; 12];
        soun_hdlr_payload[8..12].copy_from_slice(b"soun");
        let soun_hdlr = make_box(b"hdlr", &soun_hdlr_payload);

        let mut stsz_payload = Vec::new();
        stsz_payload.extend_from_slice(&0u32.to_be_bytes()); // fullbox
        stsz_payload.extend_from_slice(&0u32.to_be_bytes()); // uniform = 0
        stsz_payload.extend_from_slice(&2u32.to_be_bytes()); // sample_count = 2
        stsz_payload.extend_from_slice(&5u32.to_be_bytes());
        stsz_payload.extend_from_slice(&7u32.to_be_bytes());
        let stsz = make_box(b"stsz", &stsz_payload);

        let mut stsc_payload = Vec::new();
        stsc_payload.extend_from_slice(&0u32.to_be_bytes()); // fullbox
        stsc_payload.extend_from_slice(&1u32.to_be_bytes()); // 1 entrada
        stsc_payload.extend_from_slice(&1u32.to_be_bytes()); // first_chunk = 1
        stsc_payload.extend_from_slice(&1u32.to_be_bytes()); // samples_per_chunk = 1
        stsc_payload.extend_from_slice(&1u32.to_be_bytes());
        let stsc = make_box(b"stsc", &stsc_payload);

        // Placeholder de stco (se calcula una vez se conoce la cabecera).
        let placeholder_stco = make_box(b"stco", &[0u8; 16]);
        let stbl_len = stsz.len() + stsc.len() + placeholder_stco.len();
        let soun_len = 8 + soun_hdlr.len() + 8 + 8 + stbl_len; // mdia + minf + stbl
        let orig_moov_len = 8 + mvhd.len() + vide_trak.len() + (8 + soun_len);
        let mdat_data_start = ftyp.len() + orig_moov_len + 8;

        // Disposición original en mdat: [VIDEO 4B][AUDIO1 5B][VIDEO 4B][AUDIO2 7B]
        let audio1_orig_off = (mdat_data_start + 4) as u32;
        let audio2_orig_off = (mdat_data_start + 4 + 5 + 4) as u32;
        let mut stco_payload = Vec::new();
        stco_payload.extend_from_slice(&0u32.to_be_bytes());
        stco_payload.extend_from_slice(&2u32.to_be_bytes());
        stco_payload.extend_from_slice(&audio1_orig_off.to_be_bytes());
        stco_payload.extend_from_slice(&audio2_orig_off.to_be_bytes());
        let stco = make_box(b"stco", &stco_payload);

        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&stsz);
        stbl_payload.extend_from_slice(&stsc);
        stbl_payload.extend_from_slice(&stco);
        let stbl = make_box(b"stbl", &stbl_payload);
        let minf = make_box(b"minf", &stbl);
        let mut soun_mdia_payload = Vec::new();
        soun_mdia_payload.extend_from_slice(&soun_hdlr);
        soun_mdia_payload.extend_from_slice(&minf);
        let soun_mdia = make_box(b"mdia", &soun_mdia_payload);
        let soun_trak = make_box(b"trak", &soun_mdia);

        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd);
        moov_payload.extend_from_slice(&vide_trak);
        moov_payload.extend_from_slice(&soun_trak);
        let moov = make_box(b"moov", &moov_payload);

        let mut mdat_payload = Vec::new();
        mdat_payload.extend_from_slice(b"VID1");
        mdat_payload.extend_from_slice(b"AUD_1");
        mdat_payload.extend_from_slice(b"VID2");
        mdat_payload.extend_from_slice(b"AUDIO_2");
        let mdat = make_box(b"mdat", &mdat_payload);

        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&ftyp);
        mp4.extend_from_slice(&moov);
        mp4.extend_from_slice(&mdat);

        let m4a = extract_mp4_audio_bytes(&mp4).expect("debería extraer audio M4A limpio");
        let stripped_moov = find_mp4_box(&m4a, 0, m4a.len(), b"moov").unwrap();
        let stripped_mdat = find_mp4_box(&m4a, 0, m4a.len(), b"mdat").unwrap();
        assert_eq!(
            &m4a[stripped_mdat.content_start..stripped_mdat.box_end],
            b"AUD_1AUDIO_2"
        );

        // Verificar que la pista de vídeo ya no está y que stco apunta al nuevo mdat.
        let mut traks = 0;
        let mut p = stripped_moov.content_start;
        while p < stripped_moov.box_end {
            let b = next_mp4_box(&m4a, p, stripped_moov.box_end).unwrap();
            if &b.kind == b"trak" {
                traks += 1;
                let mdia = find_mp4_box(&m4a, b.content_start, b.box_end, b"mdia").unwrap();
                let minf = find_mp4_box(&m4a, mdia.content_start, mdia.box_end, b"minf").unwrap();
                let stbl = find_mp4_box(&m4a, minf.content_start, minf.box_end, b"stbl").unwrap();
                let stco = find_mp4_box(&m4a, stbl.content_start, stbl.box_end, b"stco").unwrap();
                assert_eq!(
                    read_be_u32(&m4a, stco.content_start + 8).unwrap() as usize,
                    stripped_mdat.content_start
                );
                assert_eq!(
                    read_be_u32(&m4a, stco.content_start + 12).unwrap() as usize,
                    stripped_mdat.content_start + 5
                );
            }
            p = b.box_end;
        }
        assert_eq!(traks, 1);
    }

    #[test]
    fn ytdlp_checksums_are_read_per_asset() {
        let sums = "\
249ddb058234276bc449b9cd9492aad9f133bda5923c61a9e39983ae114ef17d  yt-dlp_linux
622ED48023CAC1DAA52A3BF3A6AC38F03514DE214B5F0FA069389FD0F6D17E5C *yt-dlp.exe
not-a-hash  yt-dlp_macos
";
        assert_eq!(
            sha256_from_sums(sums, "yt-dlp_linux").as_deref(),
            Some("249ddb058234276bc449b9cd9492aad9f133bda5923c61a9e39983ae114ef17d")
        );
        // Modo binario (`*`) y mayúsculas también valen.
        assert_eq!(
            sha256_from_sums(sums, "yt-dlp.exe").as_deref(),
            Some("622ed48023cac1daa52a3bf3a6ac38f03514de214b5f0fa069389fd0f6d17e5c")
        );
        assert_eq!(sha256_from_sums(sums, "yt-dlp_macos"), None);
        assert_eq!(sha256_from_sums(sums, "yt-dlp_linux_aarch64"), None);
        assert!(ytdlp_asset_name().starts_with("yt-dlp"));
    }

    #[test]
    #[ignore = "requiere conexión a GitHub; ejecutar manualmente con --ignored"]
    fn live_ytdlp_install_is_verified_and_updatable() {
        let base = std::env::temp_dir().join(format!("davusic-ytdlp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let mut paths = Paths::new();
        paths.tools = base.join("bin");
        let installed = install_ytdlp(&paths).expect("instalación verificada");
        assert!(Path::new(&installed).is_file());
        let version = managed_ytdlp_version(&paths).expect("versión anotada");
        let update = update_managed_ytdlp(&paths, false).expect("comprobación");
        assert!(!update.updated, "recién instalado ya debería estar al día");
        assert_eq!(update.version, version);
        let due = update_managed_ytdlp(&paths, true).expect("revisión automática");
        assert!(!due.updated);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    #[ignore = "requiere conexión a YouTube; ejecutar manualmente con --ignored"]
    fn live_innertube_end_to_end_audio_and_playlist() {
        let web = innertube_web_search("daft punk instant crush", 3).expect("web search ok");
        assert!(!web.is_empty(), "web search sin resultados");
        let ytm = innertube_music_search("daft punk instant crush", 3).expect("ytm search ok");
        assert!(!ytm.is_empty(), "ytm search sin resultados");

        let (pl_name, pl_tracks) = innertube_playlist(
            "https://www.youtube.com/playlist?list=PLMC9KNkIncKtPzgY-5rmhvj7fax8fdxoj",
        )
        .expect("playlist browse ok");
        assert!(!pl_name.is_empty());
        assert!(pl_tracks.len() > 50, "solo {} pistas", pl_tracks.len());

        let base = std::env::temp_dir().join("davusic-live-innertube-test");
        let _ = fs::remove_dir_all(&base);
        let mut paths = Paths::new();
        paths.streams = base.join("streams");
        paths.cache_dir = base.join("cache");
        let _ = fs::create_dir_all(&paths.streams);
        let _ = fs::create_dir_all(&paths.cache_dir);
        let stream = innertube_fetch_audio_to_streams(
            &paths,
            "khnokW3Mw24",
            "",
            "https://www.youtube.com/watch?v=khnokW3Mw24",
        )
        .expect("audio stream ok");
        assert_eq!(
            stream.path.extension().and_then(|e| e.to_str()),
            Some("m4a")
        );
        assert!(stream.duration > 330.0, "duración={}", stream.duration);

        use rodio::Source;
        let file = fs::File::open(&stream.path).expect("abrir m4a");
        let mut dec =
            rodio::Decoder::try_from(std::io::BufReader::new(file)).expect("decodificar m4a");
        let dur = dec.total_duration().map(|d| d.as_secs_f64()).unwrap_or(0.0);
        assert!(dur > 330.0, "rodio duration={dur}");
        dec.try_seek(Duration::from_secs(300))
            .expect("seek 300s ok");
        let _ = fs::remove_dir_all(&base);
    }
}
