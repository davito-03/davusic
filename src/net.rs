// Cliente HTTP compartido. Usamos el proveedor criptográfico ring para que la
// compilación cruzada a Windows, Android e iOS no dependa de CMake/NASM de aws-lc.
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

/// Certificados raíz de Mozilla incluidos en el binario.
///
/// En Android, `reqwest` usa por defecto `rustls-platform-verifier`, que necesita
/// inicializarse por JNI con el `Context` de la app y un componente Kotlin propio.
/// Sin eso, la primera conexión HTTPS termina en
/// `panic!("Expect rustls-platform-verifier to be initialized")` y la app se cierra
/// (era el cierre al buscar). Con las raíces incluidas no hace falta JNI.
#[cfg(any(test, target_os = "android"))]
fn bundled_root_certificates() -> Vec<reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
        .collect()
}

#[cfg(any(test, target_os = "android"))]
fn with_bundled_roots(
    builder: reqwest::blocking::ClientBuilder,
) -> reqwest::blocking::ClientBuilder {
    builder.tls_certs_only(bundled_root_certificates())
}

pub fn blocking_client_builder() -> reqwest::blocking::ClientBuilder {
    install_provider();
    let builder = reqwest::blocking::Client::builder();
    #[cfg(target_os = "android")]
    let builder = with_bundled_roots(builder);
    builder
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_roots_parse() {
        // Todas las raíces de Mozilla deben poder cargarse en reqwest.
        let roots = bundled_root_certificates();
        assert!(roots.len() > 100, "solo {} raíces", roots.len());
        assert_eq!(roots.len(), webpki_root_certs::TLS_SERVER_ROOT_CERTS.len());
    }

    /// Reproduce en escritorio la configuración TLS exacta de Android contra YouTube.
    #[test]
    #[ignore = "requiere conexión a Internet; ejecutar manualmente con --ignored"]
    fn android_tls_config_reaches_youtube() {
        install_provider();
        let client = with_bundled_roots(reqwest::blocking::Client::builder())
            .timeout(Duration::from_secs(20))
            .build()
            .expect("cliente con raíces incluidas");
        for url in [
            "https://www.youtube.com/generate_204",
            "https://music.youtube.com/",
            "https://lrclib.net/api/search?q=test",
            "https://open.spotify.com/",
        ] {
            let response = client
                .get(url)
                .send()
                .unwrap_or_else(|e| panic!("{url}: {e}"));
            assert!(
                response.status().is_success() || response.status().is_redirection(),
                "{url}: HTTP {}",
                response.status()
            );
        }
    }
}
