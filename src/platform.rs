// Operaciones que dependen del sistema operativo.
use std::path::Path;

pub const IS_ANDROID: bool = cfg!(target_os = "android");
pub const IS_IOS: bool = cfg!(target_os = "ios");
/// Android o iOS: sin binarios externos, sin diálogos nativos y con rutas de la app.
pub const IS_MOBILE: bool = IS_ANDROID || IS_IOS;
pub const IS_WINDOWS: bool = cfg!(target_os = "windows");
pub const IS_LINUX: bool = cfg!(target_os = "linux");

pub fn os_name() -> &'static str {
    if IS_WINDOWS {
        "windows"
    } else if IS_ANDROID {
        "android"
    } else if IS_IOS {
        "ios"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

/// Origen con el que el WebView sirve un protocolo propio (`cover`, `wallpaper`…).
///
/// WebView2 (Windows) y el WebView de Android no admiten esquemas personalizados:
/// Tauri los expone como `http://<esquema>.localhost`. En el resto se usa
/// `<esquema>://localhost`.
pub fn custom_protocol_origin(scheme: &str) -> String {
    if IS_WINDOWS || IS_ANDROID {
        format!("http://{scheme}.localhost")
    } else {
        format!("{scheme}://localhost")
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
static APP_HANDLE: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

/// Guarda el `AppHandle` para abrir enlaces con el plugin nativo en móvil.
pub fn register_app(app: &tauri::AppHandle) {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = APP_HANDLE.set(app.clone());
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
    }
}

pub fn open_url(url: &str) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        use tauri_plugin_opener::OpenerExt;
        let app = APP_HANDLE
            .get()
            .ok_or_else(|| "Davusic todavía se está iniciando.".to_string())?;
        app.opener()
            .open_url(url, None::<&str>)
            .map_err(|error| format!("No se pudo abrir el navegador: {error}"))
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("No se pudo abrir el navegador: {error}"))
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("No se pudo abrir el navegador: {error}"))
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("No se pudo abrir el navegador: {error}"))
    }
}

pub fn reveal_in_folder(path: &Path) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = path;
        Err("Abrir carpetas no está disponible en móvil.".into())
    }
    #[cfg(target_os = "windows")]
    {
        let mut command = std::process::Command::new("explorer.exe");
        if path.is_dir() {
            command.arg(path);
        } else {
            command.arg(format!("/select,{}", path.to_string_lossy()));
        }
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("No se pudo abrir la carpeta: {error}"))
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = std::process::Command::new("open");
        if path.is_dir() {
            command.arg(path);
        } else {
            command.args(["-R"]).arg(path);
        }
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("No se pudo abrir la carpeta: {error}"))
    }
    #[cfg(target_os = "linux")]
    {
        let folder = if path.is_dir() {
            path.to_path_buf()
        } else {
            path.parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| "No se encontró la ubicación del archivo.".to_string())?
        };
        std::process::Command::new("xdg-open")
            .arg(folder)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("No se pudo abrir la carpeta: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_protocol_origin_matches_platform() {
        let origin = custom_protocol_origin("cover");
        if IS_WINDOWS || IS_ANDROID {
            assert_eq!(origin, "http://cover.localhost");
        } else {
            assert_eq!(origin, "cover://localhost");
        }
    }
}
