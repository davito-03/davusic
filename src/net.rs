// Cliente HTTP compartido. Usamos el proveedor criptográfico ring para que la
// compilación cruzada a Windows y Android no dependa de CMake/NASM de aws-lc.
use std::sync::{Once, OnceLock};
use std::time::Duration;

static PROVIDER: Once = Once::new();
static API_CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
static BROWSER_CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();

fn install_provider() {
    PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

pub fn blocking_client_builder() -> reqwest::blocking::ClientBuilder {
    install_provider();
    reqwest::blocking::Client::builder()
}

/// Cliente HTTP reutilizable con keep-alive y TLS `ring` para llamadas a APIs.
pub fn blocking_client() -> Result<&'static reqwest::blocking::Client, String> {
    API_CLIENT
        .get_or_init(|| {
            blocking_client_builder()
                .timeout(Duration::from_secs(30))
                .connect_timeout(Duration::from_secs(12))
                .user_agent(format!(
                    "Davusic/{} ({}; local-first music player)",
                    env!("CARGO_PKG_VERSION"),
                    crate::platform::os_name()
                ))
                .build()
                .map_err(|error| format!("No se pudo preparar la conexión HTTP: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Cliente HTTP reutilizable para páginas públicas incrustadas (p. ej. Spotify embed).
pub fn browser_client() -> Result<&'static reqwest::blocking::Client, String> {
    BROWSER_CLIENT
        .get_or_init(|| {
            blocking_client_builder()
                .timeout(Duration::from_secs(25))
                .connect_timeout(Duration::from_secs(10))
                .user_agent(
                    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
                )
                .build()
                .map_err(|error| format!("No se pudo preparar la consulta web: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}
