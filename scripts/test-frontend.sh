#!/usr/bin/env bash
# Pruebas de extremo a extremo de la interfaz (modo navegador: demo + <audio>).
# Sirve frontend/ en local, abre un Chrome/Chromium/Brave sin ventana y ejecuta
# tests/e2e/frontend.mjs. Necesita Node 22+, Python 3 y un navegador Chromium
# (o la ruta en CHROME_BIN). No envía nada fuera del equipo.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

browser="${CHROME_BIN:-}"
if [ -z "$browser" ]; then
  for candidate in google-chrome-stable google-chrome chromium chromium-browser brave brave-browser; do
    if command -v "$candidate" >/dev/null 2>&1; then
      browser="$(command -v "$candidate")"
      break
    fi
  done
fi
if [ -z "$browser" ]; then
  echo "No se encontró Chrome, Chromium ni Brave. Define CHROME_BIN con su ruta." >&2
  exit 2
fi

# Chromium crea su socket Unix dentro de TMPDIR y esas rutas no pueden pasar de
# unos 100 bytes: con un TMPDIR muy largo se usa /tmp.
base="${TMPDIR:-/tmp}"
if [ "${#base}" -gt 60 ]; then
  base=/tmp
fi
work="$(mktemp -d "$base/davusic-e2e.XXXXXX")"
server_pid=""
browser_pid=""
cleanup() {
  local status=$?
  set +e
  [ -n "$browser_pid" ] && kill "$browser_pid" 2>/dev/null
  [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null
  # Chrome tarda un momento en cerrar sus procesos y sigue escribiendo en el
  # perfil: se espera a que salga y se reintenta el borrado. La limpieza nunca
  # cambia el resultado de las pruebas.
  for _ in $(seq 1 50); do
    { [ -n "$browser_pid" ] && kill -0 "$browser_pid" 2>/dev/null; } || break
    sleep 0.1
  done
  wait 2>/dev/null
  for _ in 1 2 3 4 5 6; do
    rm -rf "$work" 2>/dev/null && break
    sleep 0.5
  done
  exit "$status"
}
trap cleanup EXIT

free_port() {
  python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()'
}
http_port="$(free_port)"
cdp_port="$(free_port)"

python3 "$root/tests/e2e/serve.py" "$http_port" "$root/frontend" >"$work/http.log" 2>&1 &
server_pid=$!

# --disable-audio-output: salida de audio simulada (no suena nada y funciona en
# servidores sin tarjeta de sonido); el reloj del <audio> avanza igual.
TMPDIR="$work" "$browser" --headless=new --remote-debugging-port="$cdp_port" --user-data-dir="$work/profile" \
  --autoplay-policy=no-user-gesture-required --disable-audio-output --mute-audio \
  --disable-gpu --no-sandbox --no-first-run --no-default-browser-check \
  about:blank >"$work/browser.log" 2>&1 &
browser_pid=$!

if ! node "$root/tests/e2e/frontend.mjs" "http://127.0.0.1:$http_port/index.html" "$cdp_port"; then
  echo "--- registro del navegador ---" >&2
  tail -n 30 "$work/browser.log" >&2 || true
  exit 1
fi
