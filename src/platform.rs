// Operaciones que dependen del sistema operativo.
use std::path::Path;

pub const IS_ANDROID: bool = cfg!(target_os = "android");
pub const IS_IOS: bool = cfg!(target_os = "ios");
/// Android o iOS: sin binarios externos, sin diálogos nativos y con rutas de la app.
pub const IS_MOBILE: bool = IS_ANDROID || IS_IOS;
pub const IS_WINDOWS: bool = cfg!(target_os = "windows");
pub const IS_LINUX: bool = cfg!(target_os = "linux");

/// `Command` para herramientas de consola (yt-dlp, ffmpeg, curl, wget).
///
/// Davusic es una aplicación gráfica sin consola en Windows: sin
/// `CREATE_NO_WINDOW`, cada búsqueda o reproducción con yt-dlp abría durante un
/// instante una ventana negra de símbolo del sistema.
pub fn console_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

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

#[cfg(any(target_os = "android", target_os = "ios", target_os = "windows"))]
static APP_HANDLE: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

/// Guarda el `AppHandle` para usar el plugin `opener` (móvil y Windows).
pub fn register_app(app: &tauri::AppHandle) {
    #[cfg(any(target_os = "android", target_os = "ios", target_os = "windows"))]
    {
        let _ = APP_HANDLE.set(app.clone());
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "windows")))]
    {
        let _ = app;
    }
}

#[cfg(any(target_os = "android", target_os = "ios", target_os = "windows"))]
fn registered_app() -> Result<&'static tauri::AppHandle, String> {
    APP_HANDLE
        .get()
        .ok_or_else(|| "Davusic todavía se está iniciando.".to_string())
}

pub fn open_url(url: &str) -> Result<(), String> {
    // En Windows no se usa `cmd /C start`: la consola interpreta `&`, `|` o `^`
    // dentro de la URL (cortaba los enlaces con varios parámetros y permitía
    // ejecutar órdenes). El plugin llama a ShellExecute directamente.
    #[cfg(any(target_os = "android", target_os = "ios", target_os = "windows"))]
    {
        use tauri_plugin_opener::OpenerExt;
        registered_app()?
            .opener()
            .open_url(url, None::<&str>)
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
        // Abre el Explorador en la carpeta y selecciona el elemento (sin que
        // `explorer.exe` malinterprete comas o espacios de la ruta).
        use tauri_plugin_opener::OpenerExt;
        registered_app()?
            .opener()
            .reveal_item_in_dir(path)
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
