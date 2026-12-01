# Compilar Davusic

Davusic usa Tauri 2, Rust y un frontend estático. No hay `package.json`, bundler
ni servidor de desarrollo: los archivos de `frontend/` se embeben en el binario.

## Linux

### Dependencias

Arch/CachyOS:

```bash
sudo pacman -S --needed base-devel rust webkit2gtk-4.1 gtk3 librsvg pkgconf alsa-lib
```

Debian/Ubuntu:

```bash
sudo apt-get install -y \
  build-essential pkg-config \
  libwebkit2gtk-4.1-dev libgtk-3-dev \
  libayatana-appindicator3-dev librsvg2-dev \
  libasound2-dev patchelf
```

### Binario y paquetes

```bash
cargo build --release
./target/release/davusic

# Paquetes .deb y AppImage (requiere cargo-tauri)
cargo tauri build --bundles deb,appimage
```

Los paquetes quedan en `target/release/bundle/deb/` y
`target/release/bundle/appimage/`. Su lanzador sale de `assets/davusic.desktop.hbs`
(con los tipos MIME de audio para «Abrir con») y llevan la ficha AppStream
`assets/io.github.davo.davusic.metainfo.xml`.

Para instalar en el usuario actual:

```bash
./scripts/install.sh
```

## Iconos

El icono se mantiene como SVG en `assets/icon.svg`. Para regenerar los PNG de
escritorio, el `.ico`, el logo del frontend y los mipmaps de Android:

```bash
./scripts/make-icon.sh
```

Requiere `rsvg-convert` (`librsvg`) y Tauri CLI 2. El script usa el mismo icono
para Linux, Windows y Android.

## Windows

Requisitos:

- Rust estable con el toolchain **MSVC** (`x86_64-pc-windows-msvc`).
- Visual Studio Build Tools con “Desktop development with C++”.
- WebView2 Runtime. El instalador de Davusic incluye el bootstrapper.
- [Tauri CLI 2](https://v2.tauri.app/start/prerequisites/).

Compilar desde PowerShell:

```powershell
cargo build --release
cargo tauri build
```

`tauri.windows.conf.json` genera instaladores **NSIS** y **MSI** en:

```text
target\release\bundle\nsis\
target\release\bundle\msi\
```

Los instaladores no están firmados con un certificado de código. Windows puede
mostrar SmartScreen hasta que exista uno.

## Android (vista previa)

El proyecto Android se genera en `gen/android` y se mantiene versionado para que
la CI no dependa de ejecutar `tauri android init` en cada compilación.

Requisitos:

- JDK 17.
- Android 8.0 (API 26) o superior en el dispositivo.
- Android SDK con `platforms;android-36` y `build-tools;36.0.0`.
- Android NDK `27.0.12077973`.
- Rust targets de Android:
  `aarch64-linux-android`, `armv7-linux-androideabi`,
  `i686-linux-android` y `x86_64-linux-android`.

Ejemplo:

```bash
export ANDROID_HOME="$HOME/Android/Sdk"
export NDK_HOME="$ANDROID_HOME/ndk/27.0.12077973"
export ANDROID_NDK_HOME="$NDK_HOME"

rustup target add \
  aarch64-linux-android armv7-linux-androideabi \
  i686-linux-android x86_64-linux-android

cargo tauri android build --apk --ci
```

Para generar un APK release ligero para arm64 (requiere `gen/android/keystore.properties`):

```bash
cargo tauri android build --apk --ci --target aarch64
```

La CI publica **`davusic-android.apk`** compilado en modo `release` con R8, recorte de recursos y firmado con el keystore configurado en los secretos del repositorio.

### Particularidades en Android

- TLS: `reqwest` 0.13 usa `rustls-platform-verifier`, que en Android exige una
  inicialización JNI y un componente Kotlin propios; sin ellos la primera conexión
  HTTPS aborta la app. Davusic usa en Android las raíces de Mozilla incluidas en el
  binario (`webpki-root-certs`). La prueba `net::tests::android_tls_config_reaches_youtube`
  reproduce esa configuración en escritorio (`cargo test -- --ignored`).
- Rutas: en Android no hay `$HOME`, así que configuración, caché y descargas se
  guardan en las carpetas privadas de la app que resuelve Tauri (`Paths::for_app`).
- No se ejecuta `yt-dlp`: Davusic integra un cliente **InnerTube** + extractor MP4→M4A en Rust puro para buscar en YouTube / YouTube Music, importar playlists públicas y reproducir audio AAC/M4A nativo sin binarios CLI externos.
- El motor nativo `rodio` (AAudio) aplica ecualizador de 5 bandas, ReplayGain y transiciones gapless/crossfade también en pistas en streaming; la música local del dispositivo seleccionada mediante SAF / `<input type="file">` se reproduce con `<audio>` del sistema.
- Las salidas de audio de escritorio y los diálogos nativos de carpetas no aplican en Android.
- Los enlaces externos (Exportify, inicio de sesión de Spotify) se abren en el navegador del sistema con `tauri-plugin-opener`.
- Notificación multimedia y botón «atrás»: código Kotlin propio en
  `gen/android/app/src/main/java/io/github/davo/davusic/`, solo con APIs de la
  plataforma (sin dependencias nuevas):
  - `MainActivity` añade `window.DavusicAndroid` (`MediaBridge`) antes de cargar la interfaz.
  - `DavusicMedia` lleva la `MediaSession`, el foco de audio y la pausa al desconectar
    los auriculares; devuelve las órdenes a la interfaz con `window.__davusicNativeMedia`.
  - `PlaybackService` es el servicio en primer plano (`mediaPlayback`) con la
    notificación; el manifiesto declara `FOREGROUND_SERVICE` y `FOREGROUND_SERVICE_MEDIA_PLAYBACK`.
  - El botón «atrás» lo atiende la interfaz con `app.onBackButtonPress` de Tauri.

La versión de escritorio (Linux y Windows) conserva toda la funcionalidad (incluyendo `yt-dlp` opcional y conversión MP3 con `ffmpeg`).

## iOS (iPhone / iPad)

La compilación para iOS requiere macOS con Xcode, así que se hace en GitHub
Actions (`macos-15`). El proyecto Xcode (`gen/apple`) no se versiona: se genera en
cada compilación con `tauri ios init`.

Requisitos (macOS):

- Xcode 16 o superior y [XcodeGen](https://github.com/yonaskolb/XcodeGen) (`brew install xcodegen`).
- Rust target `aarch64-apple-ios` y Tauri CLI 2.

```bash
rustup target add aarch64-apple-ios
cargo tauri ios init --ci
cargo tauri icon assets/icon.svg -o /tmp/davusic-icons --ios-color '#08090f'
cp /tmp/davusic-icons/ios/*.png gen/apple/Assets.xcassets/AppIcon.appiconset/
cargo tauri ios build --ci --no-sign --target aarch64
```

La IPA queda en `gen/apple/build/arm64/` **sin firmar**; la CI la publica como
`davusic-ios-unsigned.ipa`. Se firma al instalar con KravaSigner, Sideloadly,
AltStore o similar.

Particularidades:

- `Info.ios.plist` añade `UIBackgroundModes: audio` y el motor de audio activa la
  categoría `AVAudioSessionCategoryPlayback`, para que la música siga sonando con
  la pantalla bloqueada y con el interruptor de silencio activado.
- `src/now_playing.rs` publica «Reproduciendo» (MediaPlayer) y atiende las órdenes
  remotas, las interrupciones y los cambios de salida de `AVAudioSession`.
- iOS suspende el WebView en segundo plano: la interfaz comparte la cola con el
  motor (`set_upcoming_tracks`, `src/continuation.rs`) para que siga encadenando
  canciones mientras tanto.
- Igual que en Android: sin `yt-dlp`, sin diálogos nativos de carpetas y con
  streaming integrado InnerTube.

## Actualizaciones firmadas

El actualizador (`tauri-plugin-updater`) solo instala paquetes firmados con la
clave cuya parte pública está en `plugins.updater.pubkey` de `tauri.conf.json`.
Configuración, una sola vez:

```bash
cargo tauri signer generate -w ~/.tauri/davusic-updater.key
```

- Pega el contenido de `~/.tauri/davusic-updater.key.pub` en `plugins.updater.pubkey`.
- Crea en GitHub los secretos `TAURI_SIGNING_PRIVATE_KEY` (contenido de la clave
  privada) y `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
- Guarda una copia de la clave privada: sin ella no se pueden firmar más
  actualizaciones y los usuarios tendrían que reinstalar a mano.

Con los secretos presentes, `build.yml` firma `davusic-linux-x86_64`, el AppImage,
el `.deb` y los instaladores NSIS/MSI (`cargo tauri signer sign --app-version`) y la
release publica `latest.json`, generado por `scripts/updater-manifest.py`. Sin ellos
todo compila igual y la app ofrece la descarga desde la release.

`requireSignedVersion` está activado en `tauri.conf.json`: el actualizador rechaza
firmas sin versión o con una versión distinta de la anunciada en `latest.json`.

Para probar el flujo en local, una compilación de desarrollo acepta
`DAVUSIC_UPDATE_ENDPOINT` (URL de un `latest.json`) y `DAVUSIC_UPDATE_PUBKEY`;
`cargo test` incluye una prueba completa con claves de usar y tirar.

## Pruebas de la interfaz

```bash
./scripts/test-frontend.sh
```

Sirve `frontend/` en local (con peticiones `Range`), abre Chrome, Chromium o
Brave sin ventana (o el de `CHROME_BIN`) y recorre la demo con
`tests/e2e/frontend.mjs`: cola, playlists, temporizador, ajustes, inmersivo y el
flujo de actualización con un puente de Tauri simulado. Necesita Node 22+.

## CI y releases

- `.github/workflows/ci.yml`: formato (`cargo fmt --check`), clippy con `-D warnings`,
  tests de Rust en Linux y en Windows, sintaxis del frontend, pruebas de la interfaz y build Linux.
- `.github/workflows/build.yml`: compila Linux, Windows, Android e iOS, sube
  artefactos y publica la release al empujar un tag `v*`.

```bash
git tag v0.1.8
git push origin v0.1.8
```

La release incluye `.deb`, `.AppImage`, el binario `davusic-linux-x86_64`, `.exe` (NSIS), `.msi`, `davusic-android.apk` firmada y `davusic-ios-unsigned.ipa`; con la firma del actualizador configurada, también los `.sig` y `latest.json`. Los binarios de Windows, Android e iOS se generan en GitHub Actions;
no se compilan de forma cruzada desde Linux.
