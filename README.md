# Davusic

<p align="center">
  <img src="docs/screenshots/preview.png" alt="Davusic - Reproductor Nativo Local-First" width="100%" style="border-radius: 8px;">
</p>

**Tu música, en tu equipo.** Reproductor nativo, local-first y en español para Linux y Windows, con versiones móviles para Android e iOS. Combina tu biblioteca local, búsqueda y streaming de YouTube mediante `yt-dlp`, letras de LRCLIB e importación de playlists de Spotify, YouTube Music y **Exportify**.

Davusic está hecho con **Tauri 2 + Rust** y un frontend estático sin bundler. No hay anuncios, telemetría ni servidor propio. La cuenta de Spotify es opcional y **solo se usa para leer metadatos**: Davusic no reproduce el catálogo de Spotify ni elude DRM.

> Estado: **0.1.8**. Estrena los **controles multimedia del sistema en todas las plataformas**: teclas multimedia y panel de Windows (SMTC), notificación multimedia en Android (con servicio en primer plano, así el sistema ya no cierra Davusic mientras suena) y «Reproduciendo» en la pantalla de bloqueo de iOS, con la cola sonando aunque iOS suspenda la interfaz. Además: el botón «atrás» de Android navega dentro de la app, **una sola instancia** en escritorio, **abrir archivos con Davusic** desde el gestor de archivos, yt-dlp **verificado con SHA-256** y actualizado solo, sin ventanas de consola en Windows. Pensada para Niri/DMS en CachyOS, funciona en cualquier escritorio Linux moderno con Wayland o X11, Windows 10/11, Android 8.0+ (arm64 firmado) e iOS 14+.

---

## Principios

- **Local-first**: preferencias, historial, likes, playlists y catálogo viven en tu equipo.
- **Referencias, no descargas**: las playlists importadas guardan título, artista, álbum y enlace. El audio se resuelve al pulsar play y queda en una caché temporal.
- **Spotify oficial**: OAuth 2.0 PKCE para leer playlists y Me gusta. Sin cookies, tokens ajenos, Web Playback SDK ni streaming no oficial.
- **Sin ruido**: interfaz en español, atajos, controles multimedia del sistema y una estética HUD alineada con davito.dev.

## Funciones

- **Biblioteca local**: escanea MP3, FLAC, OGG, Opus, M4A, WAV, AIFF, WavPack y otros formatos con `lofty`; lee etiquetas, carátulas, álbumes y artistas. El escaneo es incremental y en paralelo: al arrancar solo se releen los archivos que han cambiado.
- **Reproducción nativa**: motor `rodio` + Symphonia, cola, aleatorio, repetición, búsqueda de posición, volumen, silencio y reproductor inmersivo.
- **Streaming**: búsqueda en YouTube y en el catálogo de canciones de YouTube Music, y reproducción mediante `yt-dlp` en escritorio (cuando está instalado) o mediante el cliente InnerTube integrado en Android y sistemas sin binarios CLI. La coincidencia se elige comparando título, artista y duración, se recuerda para no repetir la búsqueda y la siguiente canción de la cola se precarga mientras suena la actual. El audio se guarda en caché y se poda automáticamente.
- **Búsqueda estilo Spotify**: biblioteca y YouTube en la misma barra; un resultado en línea se puede reproducir al instante.
- **Para ti**: recomendaciones privadas construidas con reproducciones, canciones completadas, saltos, búsquedas, likes y playlists.
- **Letras**: LRCLIB con letra sincronizada LRC o texto plano; se puede hacer clic en una línea para saltar a ese punto.
- **Importación**:
  - Pestaña **Exportify** asistida: abre [exportify.net](https://exportify.net/), inicia sesión con tu cuenta de Spotify (no hace falta Premium ni configurar nada) y Davusic detecta la descarga en tu carpeta de descargas y la importa, con las carátulas de los álbumes. También lista los CSV/ZIP de Exportify que ya tuvieras descargados.
  - ZIP de **Exportify**, Spotify o Google Takeout.
  - CSV/TSV de **Google Takeout** / YouTube Music.
  - Enlaces públicos de Spotify y enlaces/playlists de YouTube Music.
  - Archivos JSON, M3U/M3U8, TXT y listas pegadas a mano.
  - **Spotify OAuth**: listado, **Importar todas** (Me gusta + playlists, leídas en paralelo) y traer una a una. Las playlists que la API no deja leer se traen desde su página pública.
- **Exportar a Exportify**: genera un ZIP con un CSV por playlist (o un CSV suelto desde el detalle de una playlist) con las columnas `Track Name`, `Artist Name(s)`, `Album Name`, `Duration (ms)`, `Track URI` y `Playlist Name`.
- **Me gusta y playlists**: crea o fusiona playlists importadas, evita duplicados y lleva las listas tipo *Liked Songs* a **Biblioteca → Me gusta**.
- **Restablecimiento de fábrica**: borra biblioteca indexada, playlists, likes, historial, señales del algoritmo, preferencias, sesión de Spotify y cachés en un solo paso, conservando tus archivos de música y `yt-dlp`.
- **Temas y personalización**: Nocturno, Neón/Cyberpunk, Matrix, Ember y Claro; seis acentos; animaciones reducibles; fuentes del sistema o TTF/OTF/WOFF propios; perfil y portadas locales.
- **Sesión**: guarda cola, pista y posición al cerrar, y las restaura en pausa al abrir (sin que se oiga un instante del principio).
- **Cola editable**: quita canciones con la ✕ o la tecla `Supr`, vacía todo lo que viene después o reordénalas arrastrando. Si la siguiente ya estaba encadenada para el gapless, el motor la retira también.
- **Playlists**: renombra y cambia la descripción, quita canciones desde su menú (con «Deshacer») y expórtalas a **M3U8** para VLC, mpv, foobar2000 o Strawberry.
- **Temporizador de apagado**: botón de la luna en la barra (o en el inmersivo): 15–90 minutos con fundido final, o «al terminar esta canción».
- **Actualizaciones con un botón**: Davusic consulta las releases de GitHub y se actualiza solo (descarga, verificación de firma, instalación y reinicio). Ver [Actualizaciones](#actualizaciones).
- **Copia de seguridad**: Ajustes → **Copia de seguridad** guarda en un JSON playlists, catálogo, Me gusta, historial, preferencias, perfil, fuentes y ajustes de audio, y lo restaura en otro equipo. Además, los Me gusta, el historial y las preferencias se copian a disco por si el WebView pierde sus datos.
- **Salida de audio robusta**: si se desconectan los auriculares o el DAC, Davusic pausa y cambia a la salida predeterminada; si no hay audio al arrancar, lo reintenta al pulsar play.
- **Controles multimedia del sistema**, con carátula, posición y la canción real también en los cambios gapless y crossfade:
  - **Linux**: MPRIS (barra del escritorio, `playerctl`, teclas multimedia), volumen, saltos absolutos y relativos (`playerctl position 10+`), repetición y aleatorio. Pulsar el reproductor de la barra trae Davusic al frente y `playerctl open file:///…` reproduce un archivo.
  - **Windows**: System Media Transport Controls: teclas multimedia del teclado, panel multimedia junto al volumen de Windows 10/11, pantalla de bloqueo y auriculares Bluetooth, con aleatorio y repetición.
  - **Android**: notificación multimedia y pantalla de bloqueo, botones de auriculares y Bluetooth; pausa si otra app empieza a sonar o entra una llamada (y reanuda después) y al desconectar los auriculares. Un servicio en primer plano evita que el sistema cierre Davusic mientras suena.
  - **iOS**: «Reproduciendo» en la pantalla de bloqueo y el Centro de control, AirPods y CarPlay; las llamadas y Siri pausan y reanudan, y quitar los auriculares pausa. Con la app en segundo plano la cola sigue avanzando aunque iOS suspenda la interfaz.
- **Abrir con Davusic**: un archivo de audio abierto desde el gestor de archivos (o `davusic canción.flac`) suena al momento sin añadir su carpeta a la biblioteca; las listas M3U se importan. Si Davusic ya está abierto, se usa esa ventana: nunca arrancan dos reproductores a la vez.
- **Botón «atrás» en Android**: cierra lo que esté abierto y vuelve a la vista anterior; en Inicio deja Davusic en segundo plano sin cortar la música. En escritorio, los botones laterales del ratón y `Alt + ←/→` hacen lo mismo.
- **Multiplataforma**: mismo código Tauri para Linux, Windows, Android (arm64 release firmado) e iOS (IPA sin firmar para firmar al instalar).

## Requisitos

### Ejecutar en Linux

- PipeWire o PulseAudio y ALSA.
- Opcional: `yt-dlp` para buscar y streamear en YouTube (sin él se usa el cliente integrado). Davusic puede instalarlo bajo demanda en `~/.local/share/davusic/bin/`: lo descarga de la release oficial, comprueba su SHA-256 y lo mantiene al día.
- Opcional: `ffmpeg` si quieres convertir audio; el streaming no lo necesita.

### Ejecutar en Windows

- Windows 10/11 con WebView2. Los instaladores incluyen el bootstrapper.
- Opcional: `yt-dlp.exe` para streaming. Davusic puede instalarlo bajo demanda en `%LOCALAPPDATA%\davusic\bin\` (verificado con SHA-256 y actualizado solo).
- Opcional: `ffmpeg.exe` en `PATH` o junto a `yt-dlp.exe`.

### Android

APK **release firmada** para **arm64** (Android 8.0 / API 26 o superior). Incluye búsqueda en YouTube / YouTube Music, importación de playlists y streaming de audio directo sin `yt-dlp` (vía InnerTube + extractor MP4→M4A en Rust + motor `rodio`/AAudio con EQ y crossfade), además de selector local de audio del dispositivo. Consulta [BUILDING.md](BUILDING.md) para compilarla.

### Compilar en Arch/CachyOS

```bash
sudo pacman -S --needed base-devel rust webkit2gtk-4.1 gtk3 librsvg pkgconf alsa-lib
```

Tauri usa GTK/WebKitGTK. En otras distribuciones consulta los paquetes
equivalentes de Tauri 2. El proyecto declara Rust 1.95 o superior.

## Compilar y ejecutar

```bash
cargo build --release
./target/release/davusic
```

Para desarrollo no hace falta Node, bundler ni servidor de desarrollo: el
frontend estático se embebe en el binario.

```bash
cargo build
./target/debug/davusic
```

Pruebas:

```bash
cargo test
node --check frontend/app.js
./scripts/test-frontend.sh   # interfaz en Chrome/Chromium/Brave sin ventana
```

Instrucciones detalladas para Linux, Windows y Android: [BUILDING.md](BUILDING.md).

## Instalar en tu usuario

### Linux

```bash
./scripts/install.sh
```

El instalador compila en modo release si el binario no existe o si alguna fuente
es más nueva, y coloca:

- binario: `~/.local/bin/davusic`
- lanzador: `~/.local/share/applications/davusic.desktop`
- icono: `~/.local/share/icons/hicolor/512x512/apps/io.github.davo.davusic.png`
- regla opcional de Niri: `~/.config/niri/davusic.kdl` (solo si existe `~/.config/niri`)

También puedes generar paquetes `.deb` y AppImage con Tauri CLI:

```bash
cargo tauri build --bundles deb,appimage
```

### Windows

Descarga el instalador NSIS (`.exe`) o MSI (`.msi`) desde
[Releases](https://github.com/davito-03/davusic/releases). Los instaladores no
están firmados con un certificado comercial; SmartScreen puede pedir
confirmación.

### Android

Descarga `davusic-android.apk` desde Releases. Es una APK **release firmada** para **arm64** optimizada para móvil y tablet, con búsqueda y streaming nativo de YouTube / YouTube Music sin `yt-dlp`, reproducción local mediante selector del sistema, importación de listas (YouTube, Exportify, M3U, texto), notificación multimedia con controles en la pantalla de bloqueo y botón «atrás» que navega dentro de la app.

### iPhone / iPad (iOS)

Descarga `davusic-ios-unsigned.ipa` desde Releases. La IPA **no está firmada**: fírmala e instálala con **KravaSigner** (o Sideloadly, AltStore, ESign…) usando tu certificado. Requiere iOS 14 o superior y arm64. Incluye la misma búsqueda y streaming integrado que Android, importación de listas, audio en segundo plano con la cola avanzando y controles en la pantalla de bloqueo y el Centro de control.

1. Abre KravaSigner e importa `davusic-ios-unsigned.ipa`.
2. Firma con tu certificado/perfil e instala.
3. Si iOS lo pide, confía en el perfil en *Ajustes → General → VPN y gestión de dispositivos*.

## Uso rápido

- **Biblioteca local**: Ajustes → **Biblioteca local** → **Añadir carpeta**, o arrastra una carpeta/archivos sobre la ventana. Davusic no copia ni mueve tus archivos.
- **Abrir un archivo suelto**: clic derecho → **Abrir con → Davusic** en el gestor de archivos (en Windows, «Elegir otra aplicación»). Suena sin añadirse a la biblioteca.
- **Buscar y reproducir**: `Ctrl + K` abre la búsqueda; los resultados de YouTube se pueden reproducir directamente.
- **Importar**: `Ctrl + I`. Para Spotify, Exportify, YouTube Music, ZIP/CSV o listas de texto.
- **Exportar**: Ajustes → **Exportify** para descargar un ZIP con todas tus playlists, o el icono de descarga en una playlist concreta para un CSV.
- **Cola y panel**: `Q` abre la cola; `L` abre la letra; `I` abre el reproductor inmersivo. En la cola, `Supr` quita la canción enfocada.
- **Temporizador**: el botón de la luna de la barra inferior pausa la música pasado un rato o al terminar la canción.
- **Actualizar**: Ajustes → **Actualizaciones** → **Actualizar ahora** cuando haya una versión nueva (Davusic también avisa al abrirse).
- **Copia de seguridad**: Ajustes → **Copia de seguridad** → **Exportar** / **Restaurar**.
- **Ajustes**: `Ctrl + ,`; **Atajos**: `?`.
- **Empezar de cero**: Ajustes → **Zona de peligro** → **Restablecer todo**.

## Importar playlists

Abre el botón de importación o `Ctrl + I`:

1. **Música local**: añade una carpeta.
2. **Archivo / ZIP**: Exportify, Google Takeout o CSV/JSON/M3U/TXT.
3. **Exportify**: abre la web oficial y vuelve con el CSV o ZIP descargado.
4. **Spotify**: conecta tu cuenta con la API oficial, pega un enlace público o importa una lista concreta.
5. **YouTube Music**: pega el enlace de una playlist o mix; se lee con `yt-dlp` o mediante el cliente integrado InnerTube.
6. **Texto**: pega una lista con una canción por línea, por ejemplo `Artista - Título` o `Título · Artista`.

Después elige las playlists y pulsa **Guardar referencias**. Las coincidencias de YouTube son opcionales: si no las buscas ahora, Davusic resuelve cada canción al reproducirla. No se descarga la biblioteca completa.

## Exportify

[Exportify](https://exportify.net/) es una herramienta web independiente para exportar playlists de Spotify a CSV/ZIP. Davusic no incrusta su inicio de sesión ni comparte cookies: abre la web en tu navegador y lee los archivos exportados con su propio parser local.

- **Importar**: `Ctrl + I` → **Exportify** → **Abrir exportify.net**, descarga el ZIP (o un CSV) y vuelve a **Importar CSV o ZIP**.
- **Exportar**: Ajustes → **Exportify** → **Exportar todas mis playlists a ZIP**, o el botón de descarga en la cabecera de una playlist para un CSV individual.
- **Formato**: los CSV incluyen `Track Name`, `Artist Name(s)`, `Album Name`, `Duration (ms)`, `Track URI` y `Playlist Name`. Se pueden volver a importar en Davusic o abrir en cualquier hoja de cálculo.

No se envía tu biblioteca a Spotify ni a Exportify. La exportación se escribe en la ubicación que elijas con el diálogo nativo.

## Actualizaciones

Ajustes → **Actualizaciones** muestra la versión instalada y busca la última release publicada en [GitHub](https://github.com/davito-03/davusic/releases). Al abrir Davusic se comprueba como mucho una vez al día (se puede desactivar); si hay versión nueva aparece un aviso con el botón **Actualizar ahora**.

- **Linux y Windows**: con un clic se descarga el paquete que corresponde a cómo instalaste Davusic (binario de `scripts/install.sh`, AppImage, `.deb`, instalador NSIS o MSI), se comprueba su **firma minisign** contra la clave pública incluida en la app, se instala y Davusic se reinicia con la sesión guardada. Con `.deb` el sistema pide la contraseña (`pkexec`). Un paquete con la firma alterada se rechaza sin tocar nada.
- **Android**: el botón descarga la APK nueva de la release; Android pide confirmar la instalación.
- **iOS**: abre la release para descargar la IPA y volver a firmarla.

Mientras una release no traiga paquetes firmados (`latest.json`), el botón abre la descarga adecuada de esa release en el navegador.

### Firmar las releases (mantenimiento)

La instalación automática necesita una clave de firma. Se configura una vez:

1. Genera la clave: `cargo tauri signer generate -w ~/.tauri/davusic-updater.key` (guarda la contraseña y haz copia del archivo: sin él no se pueden firmar más actualizaciones).
2. Copia la clave **pública** (`~/.tauri/davusic-updater.key.pub`) en `plugins.updater.pubkey` de `tauri.conf.json`.
3. Añade en GitHub → *Settings → Secrets and variables → Actions* los secretos `TAURI_SIGNING_PRIVATE_KEY` (contenido de la clave privada) y `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.

Con eso, cada tag `v*` hace que `.github/workflows/build.yml` firme el binario suelto, el AppImage, el `.deb` y los instaladores de Windows con `cargo tauri signer sign --app-version`, y que `scripts/updater-manifest.py` publique `latest.json` en la release. La app tiene activado `requireSignedVersion`: solo acepta un paquete cuya firma lleve exactamente la versión anunciada, así que un `latest.json` manipulado no puede colar una versión antigua. Este repositorio ya tiene la clave configurada (ID `CF1E0552AC19722F`). Las versiones sin la clave pública incluida (las anteriores a la primera release firmada) se actualizan a mano esa primera vez.

## Restablecer de fábrica

Ajustes → **Zona de peligro** → **Restablecer todo**. Hay que escribir `BORRAR` para confirmar. La app borra los datos activos y las copias internas, limpia el almacenamiento del WebView y se recarga vacía.

Se eliminan:

- La biblioteca indexada, carpetas añadidas y carátulas.
- Me gusta, playlists, historial y señales de recomendación.
- Preferencias, perfil, temas, fuentes propias, letras y la sesión de Spotify.
- Catálogos `streams.json` y `playlists.json`, sesión de reproducción y cachés de audio, portadas y temas.
- Copias antiguas de Davusic y de la versión Auralis, para que una migración posterior no recupere datos.

Se conservan:

- Tus archivos de música, estén donde estén.
- La carpeta de descargas `~/Music/Davusic/` (si la usaste).
- `~/.local/share/davusic/bin/`, incluido `yt-dlp`.

El restablecimiento no se puede deshacer. Si quieres conservar el catálogo, haz una copia de `~/.config/davusic/` antes.

## Spotify (opcional)

Davusic no reproduce audio de Spotify. Si conectas tu cuenta, solo importa metadatos (título, artista, álbum, duración y enlace) para buscarlos en YouTube.

> **¿Sin Premium?** Usa la pestaña **Exportify** del importador: funciona con cualquier cuenta de Spotify y no necesita Client ID. Conectar la cuenta directamente exige una app de Spotify Developer, y Spotify pide Premium a su propietario.

### Inicio de sesión directo

Si el binario se compiló con un Client ID incluido, no hay nada que configurar: pulsa **Conectar con Spotify**, inicia sesión en el navegador y acepta el consentimiento oficial, igual que en Exportify.

Para incluirlo en tus compilaciones, registra una vez la app de Davusic en [Spotify Developer Dashboard](https://developer.spotify.com/dashboard) con el Redirect URI `http://127.0.0.1:43827/callback` y deja su Client ID en `spotify_client_id.txt` (raíz del repositorio) o en la variable de entorno `DAVUSIC_SPOTIFY_CLIENT_ID` al compilar. No es un secreto: el flujo PKCE no usa Client Secret.

Mientras esa app esté en **modo desarrollo**, Spotify solo deja iniciar sesión a las cuentas que añadas en *User Management* del panel (y exige Premium a la cuenta propietaria). Para abrirla a cualquiera hay que solicitar la cuota ampliada a Spotify.

### Con tu propio Client ID

Sigue disponible desde «Usar mi propio Client ID», y es el único camino si el binario no trae uno:

1. Crea una app en [Spotify Developer Dashboard](https://developer.spotify.com/dashboard).
2. Añade exactamente este **Redirect URI**: `http://127.0.0.1:43827/callback`.
3. Copia el **Client ID** (no hace falta el Client Secret) y pégalo en Ajustes o en el importador.
4. Pulsa **Conectar con Spotify** y acepta el consentimiento oficial en el navegador.

Permisos solicitados: `playlist-read-private`, `playlist-read-collaborative`, `user-library-read`, `user-read-private`.

La API oficial limita las páginas a 50 elementos. Davusic intenta primero `/playlists/{id}/tracks` y, si falla, reintenta el listado con `/playlists/{id}/items`. Algunas playlists de otros usuarios, listas editoriales o colecciones *Made for You* pueden no exponer sus pistas a apps de terceros; Davusic avisa y continúa con el resto. En modo desarrollo, Spotify exige que la cuenta propietaria de la app tenga Premium y limita quién puede autorizarla.

## Streaming y caché

`yt-dlp` resuelve el audio de YouTube y lo deja en la caché de Davusic (`~/.cache/davusic/streams/` en Linux, `%LOCALAPPDATA%\davusic\streams\` en Windows). Davusic conserva como máximo **80 archivos / 2 GB** y elimina los más antiguos. La URI canónica se guarda en el catálogo, no la ruta de caché, así que la poda no rompe la reproducción.

El catálogo de streaming y las playlists de usuario se guardan en `streams.json` y `playlists.json`, dentro de la carpeta de configuración de cada plataforma. Las preferencias pequeñas, likes, recientes, señales, letras en localStorage y el perfil viven en el WebView. El catálogo grande no cabe en `localStorage` y por eso se escribe directamente en disco.

## Datos y privacidad

| Dato | Linux | Windows |
| --- | --- | --- |
| Configuración y catálogo | `~/.config/davusic/` | `%APPDATA%\davusic\` |
| Sesión opcional de Spotify | `~/.config/davusic/spotify.json` (`0600`) | `%APPDATA%\davusic\spotify.json` |
| Sesión de reproducción | `~/.config/davusic/session.json` | `%APPDATA%\davusic\session.json` |
| Carátulas, temas y demo | `~/.cache/davusic/` | `%LOCALAPPDATA%\davusic\` |
| Caché de streaming y letras | `~/.cache/davusic/streams/`, `lyrics/` | `%LOCALAPPDATA%\davusic\streams\`, `lyrics\` |
| `yt-dlp` instalado por Davusic | `~/.local/share/davusic/bin/yt-dlp` | `%LOCALAPPDATA%\davusic\bin\yt-dlp.exe` |
| Preferencias, likes, recientes, señales y perfil | `localStorage` del WebView y copia en `~/.config/davusic/user-state.json` | `localStorage` del WebView y copia en `%APPDATA%\davusic\user-state.json` |
| Datos del WebView | `~/.local/share/io.github.davo.davusic/` | `%LOCALAPPDATA%\io.github.davo.davusic\` |

No hay telemetría. Las búsquedas y la reproducción en streaming contactan con YouTube; las letras con LRCLIB; las carátulas con los CDN de Spotify/YouTube. La API de Spotify solo se usa si conectas tu cuenta. La búsqueda de actualizaciones consulta las releases públicas de GitHub como mucho una vez al día (Ajustes → Actualizaciones → «Buscar al abrir Davusic»), sin enviar nada de tu biblioteca; con esa misma opción, si instalaste yt-dlp desde Davusic, también se mira una vez por semana si hay una versión nueva. Davusic nunca lee cookies ni tokens de otras aplicaciones.

La primera vez, Davusic copia la configuración de instalaciones anteriores si existe y migra las claves antiguas de `localStorage` a las claves nuevas. El **restablecimiento de fábrica** elimina también esas rutas heredadas (`auralis`) a propósito; una instalación normal no borra tus datos originales.

## Publicar en GitHub

El repositorio oficial es [davito-03/davusic](https://github.com/davito-03/davusic). El árbol excluye `target/`, logs, `gen/schemas` y datos locales; la licencia es MIT y el frontend no necesita Node ni un servidor de desarrollo.

`main` contiene el código y los workflows:

- `.github/workflows/ci.yml` comprueba formato y clippy, ejecuta los tests de Rust en Linux y en Windows, la sintaxis y las pruebas de la interfaz, y compila para Linux.
- `.github/workflows/build.yml` compila Linux, Windows, Android e iOS y publica una release con todos los artefactos al empujar un tag `v*`.

```bash
git push origin main
git tag v0.1.8
git push origin v0.1.8
```

La release incluye `.deb`, `.AppImage`, el binario Linux suelto `davusic-linux-x86_64`, instaladores NSIS/MSI, `davusic-android.apk` y `davusic-ios-unsigned.ipa`; con la firma configurada, también sus `.sig` y el `latest.json` del actualizador. Las compilaciones de Windows, Android e iOS se realizan en GitHub Actions, no en local.

## Atajos

| Atajo | Acción |
| --- | --- |
| `Espacio` | Reproducir / pausar |
| `←` / `→` | Retroceder / avanzar 5 s |
| `Mayús + ←` / `Mayús + →` | Pista anterior / siguiente |
| `Ctrl + K` | Enfocar buscador (biblioteca y YouTube) |
| `Ctrl + P` | Paleta de comandos |
| `Ctrl + F` o `/` | Enfocar el buscador |
| `Ctrl + 1…6` | Inicio, Para ti, Explorar, Biblioteca, Me gusta, Recientes |
| `Alt + ←` / `Alt + →` | Vista anterior / siguiente (también los botones laterales del ratón) |
| `Ctrl + ,` | Ajustes |
| `Ctrl + I` | Importar |
| `Ctrl + R` | Reescanear la biblioteca local |
| `Q` / `L` / `I` | Cola / letra / reproductor inmersivo |
| `Supr` | Quitar de la cola la canción enfocada |
| `M` / `S` / `R` | Silenciar / aleatorio / repetición |
| `?` | Ver todos los atajos |

## Arquitectura

<p align="center">
  <img src="docs/screenshots/architecture.png" alt="Arquitectura técnica de Davusic" width="100%" style="border-radius: 8px;">
</p>

Davusic desacopla el frontend estático de los subsistemas nativos mediante comandos IPC de Tauri 2: el motor de audio `rodio` se ejecuta en un hilo de baja latencia con decodificadores Symphonia, mientras que `lofty` procesa etiquetas en paralelo y `yt-dlp` resuelve streaming efímero gestionado por un recolector LRU en disco.

## Estructura

```text
src/
  main.rs            Entrada de escritorio; llama a davusic_lib::run()
  lib.rs             Comandos Tauri, protocolos, eventos y arranque compartido
  audio.rs           Motor nativo (gapless, crossfade, EQ, recuperación de salida) y demo embebida
  continuation.rs    Lista de próximas canciones para que el motor siga solo (iOS en segundo plano)
  backup.rs          Copia de seguridad: formato, validación y restauración
  library.rs         Escaneo, carátulas e IDs de la biblioteca
  theme.rs           Temas fijos y utilidades de imagen
  palette.rs         Extracción de paletas
  paths.rs           Rutas de datos, caché, herramientas y restablecimiento
  playlist_import.rs Parser de ZIP/CSV/JSON/M3U y exportador compatible con Exportify
  spotify.rs         OAuth PKCE, playlists y Me gusta
  youtube.rs         yt-dlp (escritorio), cliente InnerTube, extractor MP4→M4A y caché
  updates.rs         Actualizaciones desde GitHub (actualizador firmado y descarga manual)
  lyrics.rs          LRCLIB
  mpris.rs           Controles multimedia en Linux (MPRIS)
  smtc.rs            Controles multimedia en Windows (System Media Transport Controls)
  now_playing.rs     Controles multimedia en iOS («Reproduciendo», órdenes remotas, interrupciones)
  media_stub.rs      Controles multimedia no-op para el resto (Android los lleva la interfaz)
  dialogs.rs         Diálogos nativos de archivos (stub en Android e iOS)
  platform.rs        Abrir enlaces, revelar carpetas, procesos sin consola en Windows y detección de SO
  net.rs             Cliente HTTP con rustls/ring (raíces de Mozilla incluidas en Android)
frontend/
  index.html         Shell de la interfaz
  app.js             Estado, vistas, recomendaciones, importador y exportador
  styles.css         Diseño, temas y responsive
assets/
  icons/             Iconos de la aplicación, incluido icon.ico
  fonts/             Fuentes embebidas
  davusic.desktop    Lanzador de scripts/install.sh (tipos MIME para «Abrir con»)
  davusic.desktop.hbs Plantilla del lanzador del .deb y del AppImage
  io.github.davo.davusic.metainfo.xml  Ficha AppStream para centros de software
scripts/
  install.sh         Instalación local y regla de Niri
  make-icon.sh       Generación del icono
  make-art.py        Portadas de demostración
  make-audio.py      Audio de demostración
  test-frontend.sh   Pruebas de la interfaz en un navegador sin ventana
  updater-manifest.py latest.json del actualizador a partir de los paquetes firmados
tests/e2e/
  frontend.mjs       Pruebas de extremo a extremo de la interfaz (CDP, sin dependencias)
  serve.py           Servidor estático con peticiones Range para esas pruebas
gen/android/         Proyecto Android versionado; en app/src/main/java/…/davusic:
                     MainActivity, MediaBridge (puente con la interfaz), DavusicMedia
                     (MediaSession, foco de audio) y PlaybackService (notificación)
Info.ios.plist       Claves extra de iOS (audio en segundo plano); gen/apple se genera en la CI
.github/
  workflows/ci.yml   Formato, clippy, tests (también en Windows), pruebas de la interfaz y build Linux
  workflows/build.yml Compilaciones Linux/Windows/Android/iOS y release
```

## Límites conocidos

- El streaming depende de YouTube; cuando se usa `yt-dlp` en escritorio puede requerir actualizarlo si cambian sus extractores, y el respaldo InnerTube usa clientes públicos estándar sin requerir sesión ni binarios externos.
- No hay reproducción oficial del catálogo de Spotify ni descarga de audio de Spotify.
- Las playlists de otros usuarios y las listas editoriales pueden estar restringidas por la API de Spotify.
- La importación de Spotify no se ha podido probar de extremo a extremo sin un Client ID y una cuenta autorizada.
- Exportify es un servicio externo: su disponibilidad y su flujo de inicio de sesión dependen de su proyecto, no de Davusic.
- El restablecimiento de fábrica no borra archivos de música personales, descargas de `~/Music/Davusic/` ni `yt-dlp`; es deliberado para evitar pérdidas irreversibles.
- Las pruebas de la interfaz (`./scripts/test-frontend.sh`) usan el modo navegador con la demo y puentes simulados de Tauri, Android e iOS; el motor nativo, MPRIS y el actualizador se prueban con tests de Rust. La notificación de Android y la pantalla de bloqueo de iOS solo se comprueban compilando en la CI y en un dispositivo.
- En Android e iOS no hay escaneo automático de carpetas del sistema (los archivos locales se añaden desde el selector del sistema y las listas/streams mediante streaming integrado).
- En Android, quitar Davusic de las apps recientes lo cierra (la cola vive en la interfaz); con la app en segundo plano sigue sonando con su notificación.
- En iOS, con la app en segundo plano, «anterior» desde la pantalla de bloqueo con menos de 3 s de canción espera a que vuelvas a la app (la cola anterior vive en la interfaz).
- En Windows no se registran asociaciones de archivos al instalar (no se cambia tu reproductor predeterminado): usa «Abrir con → Elegir otra aplicación».
- La IPA de iOS se publica sin firmar; hay que firmarla al instalar. El inicio de sesión de Spotify en iOS puede fallar si el sistema suspende la app mientras está abierto el navegador.
- Los instaladores de Windows no están firmados con un certificado comercial (`davusic-android.apk` sí está firmado con keystore de distribución). Las actualizaciones automáticas se verifican con su propia firma minisign.
- Android e iOS no pueden reemplazarse a sí mismos: la actualización descarga la APK (o abre la release de la IPA) y el sistema pide confirmar.

## Auditoría

La revisión técnica completa del proyecto, las decisiones de compatibilidad y las verificaciones de esta versión se documentan en el vault de Obsidian:

`/home/davo/Sync/Dabot-Vault/16-Davusic/Auditoría del Proyecto 2026-10-26.md`

## Licencia

MIT. Consulta [LICENSE](LICENSE).
