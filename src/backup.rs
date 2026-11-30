// Copia de seguridad completa de los datos de Davusic en un único archivo JSON:
// playlists, catálogo de streaming, Me gusta, historial, preferencias, perfil,
// fuentes propias y ajustes (carpetas y audio). Nunca incluye archivos de música
// ni la sesión de Spotify.
use serde_json::{json, Map, Value};

use crate::models::Config;

pub const FORMAT: &str = "davusic-backup";
pub const VERSION: u64 = 1;
/// Miles de pistas con portadas y fuentes propias caben con holgura.
pub const MAX_BYTES: u64 = 96 * 1024 * 1024;

/// Contenido de una copia ya validada.
#[derive(Debug, Clone, Default)]
pub struct Backup {
    pub frontend: Map<String, Value>,
    pub streams: Vec<Value>,
    pub playlists: Vec<Value>,
    pub fonts: Map<String, Value>,
    pub config: Option<Config>,
    pub created_at: u64,
}

fn object_or_empty(value: Value) -> Value {
    if value.is_object() {
        value
    } else {
        Value::Object(Map::new())
    }
}

/// Documento que se escribe en disco.
pub fn build(
    frontend: Value,
    streams: Vec<Value>,
    playlists: Vec<Value>,
    fonts: Value,
    config: &Config,
    created_at: u64,
) -> Value {
    json!({
        "format": FORMAT,
        "version": VERSION,
        "app_version": env!("CARGO_PKG_VERSION"),
        "created_at": created_at,
        "frontend": object_or_empty(frontend),
        "streams": streams,
        "playlists": playlists,
        "fonts": object_or_empty(fonts),
        "config": config,
    })
}

fn objects(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| item.is_object())
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn has_text(value: &Value, key: &str) -> bool {
    value
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
}

/// Valida una copia y separa sus partes. Rechaza archivos que no sean copias de
/// Davusic y copias de un formato más nuevo que esta versión no sabe leer.
pub fn parse(raw: &str) -> Result<Backup, String> {
    let value: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|_| "El archivo no es una copia de seguridad de Davusic válida.".to_string())?;
    let Some(root) = value.as_object() else {
        return Err("El archivo no es una copia de seguridad de Davusic válida.".into());
    };
    if root.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err("Este archivo no es una copia de seguridad de Davusic.".into());
    }
    let version = root.get("version").and_then(Value::as_u64).unwrap_or(0);
    if version == 0 {
        return Err("La copia de seguridad no indica su formato.".into());
    }
    if version > VERSION {
        return Err(format!(
            "Esta copia se hizo con una versión más nueva de Davusic (formato {version}). Actualiza la app para restaurarla."
        ));
    }
    let playlists = objects(root.get("playlists"))
        .into_iter()
        .filter(|playlist| has_text(playlist, "id") && has_text(playlist, "name"))
        .collect();
    let streams = objects(root.get("streams"))
        .into_iter()
        .filter(|track| has_text(track, "id") && has_text(track, "title"))
        .collect();
    Ok(Backup {
        frontend: root
            .get("frontend")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        streams,
        playlists,
        fonts: root
            .get("fonts")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        config: root
            .get("config")
            .cloned()
            .and_then(|config| serde_json::from_value::<Config>(config).ok()),
        created_at: root.get("created_at").and_then(Value::as_u64).unwrap_or(0),
    })
}

/// Ajustes de la copia listos para usar: sin carpetas vacías ni repetidas. Las
/// carpetas que no existan en este equipo se conservan (un disco externo puede
/// no estar montado al restaurar); el escaneo simplemente las salta.
pub fn restored_config(mut config: Config) -> Config {
    let mut seen = std::collections::HashSet::new();
    config.folders = config
        .folders
        .into_iter()
        .map(|folder| folder.trim().to_string())
        .filter(|folder| !folder.is_empty() && seen.insert(folder.clone()))
        .collect();
    for optional in [
        &mut config.wallpaper_dir,
        &mut config.download_dir,
        &mut config.exportify_dir,
        &mut config.audio_device,
    ] {
        if optional
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            *optional = None;
        }
    }
    config
}

/// Fecha `AAAA-MM-DD` (UTC) para el nombre sugerido del archivo.
pub fn date_stamp(unix_secs: u64) -> String {
    // Algoritmo de días civiles de Howard Hinnant.
    let days = (unix_secs / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> Config {
        Config {
            folders: vec![
                "/home/ana/Música".into(),
                " /home/ana/Música ".into(),
                "".into(),
                "/media/externo".into(),
            ],
            wallpaper_dir: Some("  ".into()),
            crossfade_secs: 4.0,
            eq_enabled: true,
            eq_bands: [1.0, 0.0, -2.0, 0.0, 3.0],
            ..Config::default()
        }
    }

    #[test]
    fn backup_round_trip_keeps_every_section() {
        let document = build(
            json!({ "likes": ["a", "b"], "prefs": { "theme": "neon" } }),
            vec![json!({ "id": "stream-x", "title": "Bajamar" })],
            vec![json!({ "id": "playlist-1", "name": "Noche", "track_ids": ["a"] })],
            json!({ "sans": { "name": "Mi fuente.ttf" } }),
            &sample_config(),
            1_764_460_800,
        );
        let raw = serde_json::to_string_pretty(&document).unwrap();
        let backup = parse(&raw).expect("la copia se puede leer");
        assert_eq!(backup.frontend["likes"], json!(["a", "b"]));
        assert_eq!(backup.streams.len(), 1);
        assert_eq!(backup.playlists[0]["name"], "Noche");
        assert_eq!(backup.fonts["sans"]["name"], "Mi fuente.ttf");
        assert_eq!(backup.created_at, 1_764_460_800);
        let config = backup.config.expect("ajustes incluidos");
        assert!((config.crossfade_secs - 4.0).abs() < f32::EPSILON);
        assert!(config.eq_enabled);
    }

    #[test]
    fn rejects_other_files_and_newer_formats() {
        assert!(parse("no es json").is_err());
        assert!(parse(r#"{"playlists": []}"#).is_err());
        assert!(parse(r#"{"format": "otra-app", "version": 1}"#).is_err());
        let newer = parse(r#"{"format": "davusic-backup", "version": 99}"#).unwrap_err();
        assert!(newer.contains("más nueva"), "{newer}");
        let minimal = parse("\u{feff}{\"format\": \"davusic-backup\", \"version\": 1}").unwrap();
        assert!(minimal.playlists.is_empty() && minimal.config.is_none());
    }

    #[test]
    fn drops_malformed_entries() {
        let raw = json!({
            "format": FORMAT,
            "version": 1,
            "frontend": "texto",
            "streams": [{ "id": "s1", "title": "Ok" }, { "id": "s2" }, 7],
            "playlists": [{ "id": "p1", "name": "Buena" }, { "name": "Sin id" }, "x"],
            "fonts": [],
        })
        .to_string();
        let backup = parse(&raw).unwrap();
        assert!(backup.frontend.is_empty());
        assert_eq!(backup.streams.len(), 1);
        assert_eq!(backup.playlists.len(), 1);
        assert!(backup.fonts.is_empty());
    }

    #[test]
    fn restored_config_is_cleaned() {
        let config = restored_config(sample_config());
        assert_eq!(config.folders, vec!["/home/ana/Música", "/media/externo"]);
        assert_eq!(config.wallpaper_dir, None);
    }

    #[test]
    fn date_stamp_matches_calendar() {
        assert_eq!(date_stamp(0), "1970-01-01");
        assert_eq!(date_stamp(951_782_400), "2000-02-29");
        assert_eq!(date_stamp(1_796_083_200), "2026-12-01");
    }
}
