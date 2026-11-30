// Actualizaciones desde las releases de GitHub.
//
// En escritorio se usa el actualizador oficial de Tauri: lee `latest.json` de la
// última release, descarga el paquete que corresponde a cómo se instaló Davusic
// (binario suelto, AppImage, .deb, instalador NSIS o MSI), comprueba su firma
// minisign con la clave pública de `tauri.conf.json` y lo instala con un botón.
//
// Si la release no trae manifiesto firmado, o en Android e iOS (donde una app no
// puede reemplazarse a sí misma), se consulta la API de GitHub y el botón abre la
// descarga adecuada (instalador, APK o la página de la release).
use serde::Serialize;
use serde_json::Value;
use tauri::AppHandle;

pub const REPOSITORY: &str = "davito-03/davusic";
const RELEASES_API: &str = "https://api.github.com/repos/davito-03/davusic/releases/latest";
const RELEASES_PAGE: &str = "https://github.com/davito-03/davusic/releases/latest";

/// Resultado de buscar actualizaciones, tal como lo muestra la interfaz.
#[derive(Clone, Debug, Default, Serialize)]
pub struct UpdateInfo {
    pub current_version: String,
    pub available: bool,
    pub version: String,
    pub notes: String,
    pub date: String,
    /// `install`: se descarga, se verifica y se instala dentro de la app.
    /// `download`: el botón abre la descarga en el navegador.
    pub mode: String,
    /// Cómo está instalado Davusic: `binary`, `appimage`, `deb`, `rpm`, `nsis`,
    /// `msi`, `android`, `ios`…
    pub install_kind: String,
    pub download_url: String,
    pub page_url: String,
    pub asset_name: String,
}

// ---------- versiones ----------

/// Versión semántica sencilla (`1.2.3`, `v1.2.3`, `1.2.3-beta.1`). Una versión
/// final va por delante de sus prerreleases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    core: (u64, u64, u64),
    pre: Option<String>,
}

impl Version {
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().trim_start_matches(['v', 'V']);
        let raw = raw.split('+').next().unwrap_or(raw);
        let (core, pre) = match raw.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_string())),
            Some(_) => return None,
            None => (raw, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() > 3 {
            return None;
        }
        let mut numbers = [0u64; 3];
        for (slot, part) in numbers.iter_mut().zip(&parts) {
            *slot = part.parse().ok()?;
        }
        Some(Self {
            core: (numbers[0], numbers[1], numbers[2]),
            pre,
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        self.core
            .cmp(&other.core)
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (Version::parse(candidate), Version::parse(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

// ---------- releases de GitHub ----------

#[derive(Clone, Debug, Default)]
pub struct GithubAsset {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, Default)]
pub struct GithubRelease {
    pub version: String,
    pub notes: String,
    pub date: String,
    pub page_url: String,
    pub assets: Vec<GithubAsset>,
}

pub fn release_from_json(value: &Value) -> Option<GithubRelease> {
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    if value.get("draft").and_then(Value::as_bool) == Some(true)
        || value.get("prerelease").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let tag = text("tag_name");
    Version::parse(&tag)?;
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .map(|assets| {
            assets
                .iter()
                .filter_map(|asset| {
                    let name = asset.get("name")?.as_str()?.trim().to_string();
                    let url = asset
                        .get("browser_download_url")?
                        .as_str()?
                        .trim()
                        .to_string();
                    url.starts_with("https://")
                        .then_some(GithubAsset { name, url })
                })
                .collect()
        })
        .unwrap_or_default();
    let page_url = text("html_url");
    Some(GithubRelease {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        notes: text("body"),
        date: text("published_at"),
        page_url: if page_url.starts_with("https://") {
            page_url
        } else {
            RELEASES_PAGE.to_string()
        },
        assets,
    })
}

/// Cómo se instaló esta copia de Davusic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallKind {
    WindowsNsis,
    WindowsMsi,
    LinuxAppImage,
    LinuxDeb,
    LinuxRpm,
    LinuxBinary,
    Android,
    Ios,
    Other,
}

impl InstallKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::WindowsNsis => "nsis",
            Self::WindowsMsi => "msi",
            Self::LinuxAppImage => "appimage",
            Self::LinuxDeb => "deb",
            Self::LinuxRpm => "rpm",
            Self::LinuxBinary => "binary",
            Self::Android => "android",
            Self::Ios => "ios",
            Self::Other => "other",
        }
    }

    pub fn current() -> Self {
        if crate::platform::IS_ANDROID {
            return Self::Android;
        }
        if crate::platform::IS_IOS {
            return Self::Ios;
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            use tauri::utils::config::BundleType;
            match tauri::utils::platform::bundle_type() {
                Some(BundleType::Nsis) => return Self::WindowsNsis,
                Some(BundleType::Msi) => return Self::WindowsMsi,
                Some(BundleType::AppImage) => return Self::LinuxAppImage,
                Some(BundleType::Deb) => return Self::LinuxDeb,
                Some(BundleType::Rpm) => return Self::LinuxRpm,
                _ => {}
            }
        }
        if crate::platform::IS_WINDOWS {
            Self::WindowsNsis
        } else if crate::platform::IS_LINUX {
            if std::env::var_os("APPIMAGE").is_some() {
                Self::LinuxAppImage
            } else {
                Self::LinuxBinary
            }
        } else {
            Self::Other
        }
    }
}

/// Archivo de la release que el usuario puede abrir para actualizar a mano.
/// Un binario suelto o iOS (la IPA hay que volver a firmarla) llevan a la página.
pub fn download_asset(release: &GithubRelease, kind: InstallKind) -> Option<&GithubAsset> {
    let ends = |suffix: &str| {
        release
            .assets
            .iter()
            .find(|asset| asset.name.to_ascii_lowercase().ends_with(suffix))
    };
    match kind {
        InstallKind::WindowsNsis => ends("-setup.exe").or_else(|| ends(".msi")),
        InstallKind::WindowsMsi => ends(".msi").or_else(|| ends("-setup.exe")),
        InstallKind::LinuxAppImage => ends(".appimage"),
        InstallKind::LinuxDeb => ends(".deb"),
        InstallKind::LinuxRpm => ends(".rpm"),
        InstallKind::Android => release
            .assets
            .iter()
            .find(|asset| asset.name == "davusic-android.apk")
            .or_else(|| ends(".apk")),
        InstallKind::LinuxBinary | InstallKind::Ios | InstallKind::Other => None,
    }
}

/// Información para el modo «descarga» a partir de una release de GitHub.
pub fn info_from_release(release: &GithubRelease, current: &str, kind: InstallKind) -> UpdateInfo {
    let available = is_newer(&release.version, current);
    let asset = download_asset(release, kind);
    UpdateInfo {
        current_version: current.to_string(),
        available,
        version: release.version.clone(),
        notes: release.notes.chars().take(4000).collect(),
        date: release.date.clone(),
        mode: "download".into(),
        install_kind: kind.name().into(),
        download_url: asset.map(|asset| asset.url.clone()).unwrap_or_default(),
        page_url: release.page_url.clone(),
        asset_name: asset.map(|asset| asset.name.clone()).unwrap_or_default(),
    }
}

/// Consulta la última release publicada (sin borradores ni prerreleases).
pub fn latest_github_release() -> Result<GithubRelease, String> {
    let client = crate::net::blocking_client()?;
    let response = client
        .get(RELEASES_API)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .map_err(|error| format!("No se pudo consultar GitHub: {error}"))?;
    let status = response.status();
    if status.as_u16() == 404 {
        return Err("Todavía no hay versiones publicadas en GitHub.".into());
    }
    if status.as_u16() == 403 || status.as_u16() == 429 {
        return Err(
            "GitHub ha limitado las consultas por ahora. Inténtalo dentro de un rato.".into(),
        );
    }
    if !status.is_success() {
        return Err(format!(
            "GitHub respondió con el código {}.",
            status.as_u16()
        ));
    }
    let value: Value = response
        .json()
        .map_err(|_| "GitHub devolvió una respuesta que no se pudo leer.".to_string())?;
    release_from_json(&value)
        .ok_or_else(|| "La última release de GitHub no tiene un número de versión válido.".into())
}

pub fn check_github(current: &str) -> Result<UpdateInfo, String> {
    let release = latest_github_release()?;
    Ok(info_from_release(&release, current, InstallKind::current()))
}

/// Solo se abren descargas de las releases de este repositorio.
pub fn is_release_url(url: &str) -> bool {
    let prefix = format!("https://github.com/{REPOSITORY}/releases/");
    url.starts_with(&prefix) && !url.contains(char::is_whitespace)
}

// ---------- actualizador firmado (escritorio) ----------

/// Actualización encontrada por el actualizador firmado, lista para instalar.
#[derive(Default)]
pub struct UpdateState {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pending: parking_lot::Mutex<Option<tauri_plugin_updater::Update>>,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod signed {
    use super::*;
    use tauri::{Emitter, Runtime};
    use tauri_plugin_updater::{UpdaterBuilder, UpdaterExt};

    /// Clave pública configurada en `tauri.conf.json` (`plugins.updater.pubkey`).
    fn configured_pubkey<R: Runtime>(app: &AppHandle<R>) -> String {
        app.config()
            .plugins
            .0
            .get("updater")
            .and_then(|updater| updater.get("pubkey"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    }

    /// Constructor del actualizador, o `None` si no hay clave de firma configurada
    /// (las releases no traen entonces `latest.json` firmado).
    pub fn builder<R: Runtime>(app: &AppHandle<R>) -> Result<Option<UpdaterBuilder>, String> {
        let mut pubkey = configured_pubkey(app);
        let mut builder = app.updater_builder();
        // Solo en compilaciones de desarrollo: probar con un servidor local.
        if cfg!(debug_assertions) {
            if let Ok(key) = std::env::var("DAVUSIC_UPDATE_PUBKEY") {
                pubkey = key.trim().to_string();
            }
            if let Ok(endpoint) = std::env::var("DAVUSIC_UPDATE_ENDPOINT") {
                let url = endpoint
                    .trim()
                    .parse()
                    .map_err(|error| format!("Endpoint de actualización no válido: {error}"))?;
                builder = builder
                    .endpoints(vec![url])
                    .map_err(|error| error.to_string())?;
            }
        }
        if pubkey.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            builder
                .pubkey(pubkey)
                .timeout(std::time::Duration::from_secs(30)),
        ))
    }

    pub async fn check<R: Runtime>(
        app: &AppHandle<R>,
        state: &UpdateState,
    ) -> Result<Option<UpdateInfo>, String> {
        check_with(app, state, |builder| builder).await
    }

    /// Como `check`, pero permite ajustar el actualizador (las pruebas cambian el
    /// ejecutable que se reemplaza).
    pub async fn check_with<R: Runtime>(
        app: &AppHandle<R>,
        state: &UpdateState,
        customize: impl FnOnce(UpdaterBuilder) -> UpdaterBuilder,
    ) -> Result<Option<UpdateInfo>, String> {
        let Some(builder) = builder(app)? else {
            return Ok(None);
        };
        let updater = customize(builder)
            .build()
            .map_err(|error| error.to_string())?;
        let current = app.package_info().version.to_string();
        let kind = InstallKind::current();
        let found = updater.check().await.map_err(|error| error.to_string())?;
        let info = match &found {
            Some(update) => UpdateInfo {
                current_version: current,
                available: true,
                version: update.version.clone(),
                notes: update
                    .body
                    .clone()
                    .unwrap_or_default()
                    .chars()
                    .take(4000)
                    .collect(),
                date: update.date.map(|date| date.to_string()).unwrap_or_default(),
                mode: "install".into(),
                install_kind: kind.name().into(),
                download_url: update.download_url.to_string(),
                page_url: RELEASES_PAGE.into(),
                asset_name: String::new(),
            },
            None => UpdateInfo {
                version: current.clone(),
                current_version: current,
                mode: "install".into(),
                install_kind: kind.name().into(),
                page_url: RELEASES_PAGE.into(),
                ..UpdateInfo::default()
            },
        };
        *state.pending.lock() = found;
        Ok(Some(info))
    }

    pub async fn install<R: Runtime>(
        app: &AppHandle<R>,
        state: &UpdateState,
    ) -> Result<(), String> {
        let update = state.pending.lock().take().ok_or_else(|| {
            "No hay ninguna actualización preparada. Vuelve a buscar actualizaciones.".to_string()
        })?;
        let emitter = app.clone();
        let mut downloaded: u64 = 0;
        let mut last_percent: i64 = -1;
        let mut last_bytes: u64 = 0;
        update
            .download_and_install(
                move |chunk, total| {
                    downloaded += chunk as u64;
                    // Un aviso por punto porcentual (o cada 512 KB si no hay tamaño).
                    let percent = total
                        .filter(|total| *total > 0)
                        .map(|total| (downloaded * 100 / total) as i64)
                        .unwrap_or(-1);
                    let changed = if percent >= 0 {
                        percent != last_percent
                    } else {
                        downloaded - last_bytes >= 512 * 1024
                    };
                    if changed {
                        last_percent = percent;
                        last_bytes = downloaded;
                        let _ = emitter.emit(
                            "update-progress",
                            serde_json::json!({
                                "stage": "download",
                                "downloaded": downloaded,
                                "total": total,
                            }),
                        );
                    }
                },
                {
                    let emitter = app.clone();
                    move || {
                        let _ = emitter
                            .emit("update-progress", serde_json::json!({ "stage": "install" }));
                    }
                },
            )
            .await
            .map_err(|error| describe_install_error(&error.to_string()))?;
        let _ = app.emit("update-progress", serde_json::json!({ "stage": "done" }));
        Ok(())
    }

    fn describe_install_error(raw: &str) -> String {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("signed for version") || lower.contains("signed version") {
            "La versión anunciada no coincide con la firma del paquete; no se ha instalado nada."
                .into()
        } else if lower.contains("signature") {
            "La firma de la actualización no es válida; no se ha instalado nada.".into()
        } else if lower.contains("permission") || lower.contains("denied") {
            format!(
                "No hay permiso para reemplazar Davusic en su carpeta actual. Instala la nueva versión a mano. ({raw})"
            )
        } else {
            format!("No se pudo instalar la actualización: {raw}")
        }
    }
}

// ---------- comandos ----------

/// Busca una versión nueva: primero con el actualizador firmado (si la release
/// trae `latest.json`) y, si no, en la API de GitHub.
#[tauri::command]
pub async fn check_for_updates(
    app: AppHandle,
    state: tauri::State<'_, UpdateState>,
) -> Result<UpdateInfo, String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    match signed::check(&app, &state).await {
        Ok(Some(info)) => return Ok(info),
        Ok(None) => {}
        Err(error) => {
            eprintln!("Davusic: actualizador firmado no disponible ({error}); se consulta GitHub.")
        }
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let _ = &state;
    let current = app.package_info().version.to_string();
    tauri::async_runtime::spawn_blocking(move || check_github(&current))
        .await
        .map_err(|error| format!("La búsqueda de actualizaciones se interrumpió: {error}"))?
}

/// Descarga, verifica e instala la actualización encontrada. En Windows el
/// instalador cierra Davusic y lo vuelve a abrir; en Linux la interfaz llama
/// después a `restart_after_update`.
#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    state: tauri::State<'_, UpdateState>,
) -> Result<(), String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        signed::install(&app, &state).await
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = (app, state);
        Err("En el móvil la actualización se descarga desde GitHub.".into())
    }
}

#[tauri::command]
pub fn restart_after_update(app: AppHandle) {
    app.restart();
}

/// Abre en el navegador la descarga de la nueva versión (modo sin firma o móvil).
#[tauri::command]
pub fn open_update_download(url: String) -> Result<(), String> {
    let url = url.trim();
    if !is_release_url(url) {
        return Err("Ese enlace no pertenece a las releases de Davusic.".into());
    }
    crate::platform::open_url(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_compare_semantically() {
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("v0.2.0", "0.1.99"));
        assert!(is_newer("1.0.0", "1.0.0-beta.2"));
        assert!(!is_newer("1.0.0-beta.2", "1.0.0"));
        assert!(!is_newer("0.1.7", "0.1.7"));
        assert!(!is_newer("0.1.6", "0.1.7"));
        assert!(!is_newer("nightly", "0.1.7"));
        assert_eq!(Version::parse("v2"), Version::parse("2.0.0"));
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("1.x").is_none());
    }

    fn sample_release() -> Value {
        json!({
            "tag_name": "v0.2.0",
            "name": "Davusic 0.2.0",
            "body": "Novedades:\n- Actualizaciones con un botón",
            "html_url": "https://github.com/davito-03/davusic/releases/tag/v0.2.0",
            "published_at": "2026-12-01T10:00:00Z",
            "draft": false,
            "prerelease": false,
            "assets": [
                { "name": "Davusic_0.2.0_amd64.AppImage", "browser_download_url": "https://github.com/davito-03/davusic/releases/download/v0.2.0/Davusic_0.2.0_amd64.AppImage" },
                { "name": "Davusic_0.2.0_amd64.deb", "browser_download_url": "https://github.com/davito-03/davusic/releases/download/v0.2.0/Davusic_0.2.0_amd64.deb" },
                { "name": "Davusic_0.2.0_x64-setup.exe", "browser_download_url": "https://github.com/davito-03/davusic/releases/download/v0.2.0/Davusic_0.2.0_x64-setup.exe" },
                { "name": "Davusic_0.2.0_x64_en-US.msi", "browser_download_url": "https://github.com/davito-03/davusic/releases/download/v0.2.0/Davusic_0.2.0_x64_en-US.msi" },
                { "name": "davusic-android.apk", "browser_download_url": "https://github.com/davito-03/davusic/releases/download/v0.2.0/davusic-android.apk" },
                { "name": "davusic-ios-unsigned.ipa", "browser_download_url": "https://github.com/davito-03/davusic/releases/download/v0.2.0/davusic-ios-unsigned.ipa" },
                { "name": "latest.json", "browser_download_url": "https://github.com/davito-03/davusic/releases/download/v0.2.0/latest.json" },
                { "name": "raro", "browser_download_url": "http://inseguro.example/raro" }
            ]
        })
    }

    #[test]
    fn parses_github_release_and_skips_insecure_assets() {
        let release = release_from_json(&sample_release()).unwrap();
        assert_eq!(release.version, "0.2.0");
        assert!(release.notes.contains("un botón"));
        assert_eq!(release.assets.len(), 7);
        let draft = json!({ "tag_name": "v9.0.0", "draft": true });
        assert!(release_from_json(&draft).is_none());
        let beta = json!({ "tag_name": "v9.0.0-beta", "prerelease": true });
        assert!(release_from_json(&beta).is_none());
        assert!(release_from_json(&json!({ "tag_name": "nightly" })).is_none());
    }

    #[test]
    fn each_installation_gets_its_own_download() {
        let release = release_from_json(&sample_release()).unwrap();
        let name = |kind| download_asset(&release, kind).map(|asset| asset.name.as_str());
        assert_eq!(
            name(InstallKind::WindowsNsis),
            Some("Davusic_0.2.0_x64-setup.exe")
        );
        assert_eq!(
            name(InstallKind::WindowsMsi),
            Some("Davusic_0.2.0_x64_en-US.msi")
        );
        assert_eq!(
            name(InstallKind::LinuxAppImage),
            Some("Davusic_0.2.0_amd64.AppImage")
        );
        assert_eq!(name(InstallKind::LinuxDeb), Some("Davusic_0.2.0_amd64.deb"));
        assert_eq!(name(InstallKind::Android), Some("davusic-android.apk"));
        assert_eq!(
            name(InstallKind::LinuxBinary),
            None,
            "binario suelto: página de la release"
        );
        assert_eq!(
            name(InstallKind::Ios),
            None,
            "la IPA hay que firmarla: página"
        );

        let info = info_from_release(&release, "0.1.7", InstallKind::Android);
        assert!(info.available);
        assert_eq!(info.mode, "download");
        assert!(info.download_url.ends_with("/davusic-android.apk"));
        assert!(is_release_url(&info.download_url));
        let same = info_from_release(&release, "0.2.0", InstallKind::Android);
        assert!(!same.available);
    }

    #[test]
    fn only_release_links_of_this_repository_can_be_opened() {
        assert!(is_release_url(
            "https://github.com/davito-03/davusic/releases/download/v0.2.0/davusic-android.apk"
        ));
        assert!(is_release_url(
            "https://github.com/davito-03/davusic/releases/latest"
        ));
        assert!(!is_release_url(
            "https://github.com/otra/app/releases/latest"
        ));
        assert!(!is_release_url(
            "https://example.com/davito-03/davusic/releases/x"
        ));
        assert!(!is_release_url("javascript:alert(1)"));
    }

    /// Flujo firmado completo con claves de usar y tirar: manifiesto `latest.json`
    /// servido por HTTP local, descarga, verificación minisign y reemplazo del
    /// ejecutable (el caso de un binario suelto en Linux, como `install.sh`).
    #[cfg(target_os = "linux")]
    mod signed_flow {
        use super::*;
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        fn base64(data: &[u8]) -> String {
            const TABLE: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for chunk in data.chunks(3) {
                let b = [
                    chunk[0],
                    *chunk.get(1).unwrap_or(&0),
                    *chunk.get(2).unwrap_or(&0),
                ];
                let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
                for i in 0..4 {
                    if i <= chunk.len() {
                        out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
                    } else {
                        out.push('=');
                    }
                }
            }
            out
        }

        type Routes = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

        /// Servidor HTTP mínimo con rutas fijas que se pueden cambiar entre pruebas.
        fn serve(routes: Routes) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => request.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&request);
                    let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let body = routes
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|(route, _)| *route == path)
                        .map(|(_, body)| body.clone());
                    let (status, body) = match body {
                        Some(body) => ("200 OK", body),
                        None => ("404 Not Found", b"no".to_vec()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
            });
            base
        }

        fn signature(keys: &minisign::KeyPair, payload: &[u8]) -> String {
            let signed = minisign::sign(
                Some(&keys.pk),
                &keys.sk,
                std::io::Cursor::new(payload),
                // Como `cargo tauri signer sign --app-version 99.0.0`.
                Some("timestamp:0\tfile:davusic-linux-x86_64\tversion:99.0.0"),
                None,
            )
            .unwrap();
            base64(signed.into_string().as_bytes())
        }

        fn manifest(base: &str, signature: &str) -> Vec<u8> {
            json!({
                "version": "99.0.0",
                "notes": "Versión de prueba del actualizador",
                "pub_date": "2026-12-01T00:00:00Z",
                "platforms": {
                    "linux-x86_64": { "url": format!("{base}/davusic-linux-x86_64"), "signature": signature },
                    "windows-x86_64": { "url": format!("{base}/setup.exe"), "signature": signature }
                }
            })
            .to_string()
            .into_bytes()
        }

        fn elf(marker: &[u8]) -> Vec<u8> {
            let mut bytes = b"\x7fELF\x02\x01\x01\x00".to_vec();
            bytes.resize(4096, 0);
            bytes.extend_from_slice(marker);
            bytes
        }

        #[test]
        fn signed_update_replaces_the_binary_and_rejects_bad_signatures() {
            let keys = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
            let pubkey = base64(keys.pk.to_box().unwrap().to_string().as_bytes());
            let payload = elf(b"davusic 99.0.0");
            let routes: Routes = Arc::new(Mutex::new(Vec::new()));
            let base = serve(routes.clone());
            *routes.lock().unwrap() = vec![
                (
                    "/latest.json".into(),
                    manifest(&base, &signature(&keys, &payload)),
                ),
                ("/davusic-linux-x86_64".into(), payload.clone()),
            ];

            let mut context = tauri::test::mock_context(tauri::test::noop_assets());
            context.config_mut().plugins.0.insert(
                "updater".into(),
                json!({
                    "pubkey": pubkey,
                    "endpoints": [format!("{base}/latest.json")],
                    "requireSignedVersion": true
                }),
            );
            let app = tauri::test::mock_builder()
                .plugin(tauri_plugin_updater::Builder::new().build())
                .build(context)
                .expect("app de prueba");
            let handle = app.handle().clone();
            let state = UpdateState::default();

            let root = std::env::temp_dir().join(format!(
                "davusic-updater-test-{}-{}",
                std::process::id(),
                crate::paths::stable_hash(&base)
            ));
            std::fs::create_dir_all(&root).unwrap();
            let exe = root.join("davusic");
            let original = elf(b"davusic 0.1.7");
            std::fs::write(&exe, &original).unwrap();
            let target = exe.clone();

            let info = tauri::async_runtime::block_on(super::signed::check_with(
                &handle,
                &state,
                move |builder| builder.executable_path(&target),
            ))
            .expect("la comprobación funciona")
            .expect("hay clave configurada");
            assert!(info.available);
            assert_eq!(info.version, "99.0.0");
            assert_eq!(info.mode, "install");
            assert_eq!(info.notes, "Versión de prueba del actualizador");

            tauri::async_runtime::block_on(super::signed::install(&handle, &state))
                .expect("la actualización firmada se instala");
            assert_eq!(
                std::fs::read(&exe).unwrap(),
                payload,
                "el binario se reemplazó"
            );
            assert!(
                tauri::async_runtime::block_on(super::signed::install(&handle, &state)).is_err(),
                "no se puede instalar dos veces la misma"
            );

            // Paquete manipulado: la firma no corresponde y no se toca nada.
            std::fs::write(&exe, &original).unwrap();
            let tampered = elf(b"davusic 99.0.0 con sorpresa");
            routes.lock().unwrap()[1].1 = tampered;
            let target = exe.clone();
            let info = tauri::async_runtime::block_on(super::signed::check_with(
                &handle,
                &state,
                move |builder| builder.executable_path(&target),
            ))
            .unwrap()
            .unwrap();
            assert!(info.available);
            let error = tauri::async_runtime::block_on(super::signed::install(&handle, &state))
                .expect_err("la firma no coincide");
            assert!(error.contains("firma"), "{error}");
            assert_eq!(
                std::fs::read(&exe).unwrap(),
                original,
                "el binario sigue intacto"
            );

            // Sin clave en la configuración se usa la API de GitHub.
            let mut context = tauri::test::mock_context(tauri::test::noop_assets());
            context.config_mut().plugins.0.insert(
                "updater".into(),
                json!({ "pubkey": "", "endpoints": [format!("{base}/latest.json")] }),
            );
            let unsigned = tauri::test::mock_builder()
                .plugin(tauri_plugin_updater::Builder::new().build())
                .build(context)
                .unwrap();
            let none =
                tauri::async_runtime::block_on(super::signed::check(unsigned.handle(), &state))
                    .unwrap();
            assert!(none.is_none());
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// Consulta real a GitHub (red). `cargo test -- --ignored`.
    #[test]
    #[ignore = "requiere conexión a GitHub; ejecutar manualmente con --ignored"]
    fn live_latest_release_is_readable() {
        let release = latest_github_release().expect("la API de GitHub responde");
        assert!(Version::parse(&release.version).is_some());
        assert!(!release.assets.is_empty());
        let info = info_from_release(&release, "0.0.1", InstallKind::Android);
        assert!(info.available);
        assert!(info.download_url.ends_with(".apk"), "{}", info.download_url);
    }
}
