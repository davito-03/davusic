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
`target/release/bundle/appimage/`.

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

- No se ejecuta `yt-dlp`: Davusic integra un cliente **InnerTube** + extractor MP4→M4A en Rust puro para buscar en YouTube / YouTube Music, importar playlists públicas y reproducir audio AAC/M4A nativo sin binarios CLI externos.
- El motor nativo `rodio` (AAudio) aplica ecualizador de 5 bandas, ReplayGain y transiciones gapless/crossfade también en pistas en streaming; la música local del dispositivo seleccionada mediante SAF / `<input type="file">` se reproduce con `<audio>` del sistema.
- Las salidas de audio de escritorio, los diálogos nativos de carpetas y MPRIS no aplican en Android.

La versión de escritorio (Linux y Windows) conserva toda la funcionalidad (incluyendo `yt-dlp` opcional y conversión MP3 con `ffmpeg`).

## CI y releases

- `.github/workflows/ci.yml`: tests de Rust, sintaxis del frontend y build Linux.
- `.github/workflows/build.yml`: compila Linux, Windows y Android, sube
  artefactos y publica la release al empujar un tag `v*`.

```bash
git tag v0.1.5
git push origin v0.1.5
```

La release incluye `.deb`, `.AppImage`, `.exe` (NSIS), `.msi` y `davusic-android.apk` firmada. Los binarios de Windows y Android se generan en GitHub Actions;
no se compilan de forma cruzada desde Linux.
