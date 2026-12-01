// Pruebas de extremo a extremo de la interfaz de Davusic en modo navegador
// (biblioteca demo + <audio>), conducidas por el protocolo DevTools (CDP) de un
// Chrome/Chromium/Brave sin ventana. Sin dependencias: Node 22+ trae WebSocket.
//
// Lo normal es lanzarlas con `./scripts/test-frontend.sh`, que sirve `frontend/`
// y abre el navegador. A mano:
//   node tests/e2e/frontend.mjs http://127.0.0.1:<puerto>/index.html <puerto-cdp>
const [, , appUrl, cdpPort] = process.argv;
if (!appUrl || !cdpPort) {
  console.error('uso: node tests/e2e/frontend.mjs <url-de-index.html> <puerto-cdp>');
  process.exit(2);
}
if (typeof WebSocket === 'undefined') {
  console.error('Hace falta Node 22 o superior (WebSocket global).');
  process.exit(2);
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
let failures = 0;
let passes = 0;
const pageErrors = [];

function check(label, ok, detail = '') {
  if (ok) {
    passes += 1;
    console.log(`  PASS  ${label}`);
  } else {
    failures += 1;
    console.log(`  FAIL  ${label}${detail ? `  →  ${detail}` : ''}`);
  }
}

async function targets() {
  // Hasta 30 s: en los runners de la CI Chrome a veces tarda en abrir el puerto.
  for (let i = 0; i < 150; i += 1) {
    try {
      const list = await (await fetch(`http://127.0.0.1:${cdpPort}/json`)).json();
      const page = list.find((t) => t.type === 'page');
      if (page) return page;
    } catch (_) {}
    await sleep(200);
  }
  throw new Error('No se pudo conectar con el navegador headless');
}

for (let i = 0; i < 60; i += 1) {
  try {
    if ((await fetch(appUrl)).ok) break;
  } catch (_) {}
  await sleep(200);
}
const page = await targets();
const ws = new WebSocket(page.webSocketDebuggerUrl);
await new Promise((resolve, reject) => {
  ws.onopen = resolve;
  ws.onerror = reject;
});
let nextId = 0;
const pending = new Map();
ws.onmessage = (event) => {
  const msg = JSON.parse(event.data);
  if (msg.id && pending.has(msg.id)) {
    pending.get(msg.id)(msg);
    pending.delete(msg.id);
    return;
  }
  if (msg.method === 'Runtime.exceptionThrown') {
    pageErrors.push(msg.params.exceptionDetails?.exception?.description || msg.params.exceptionDetails?.text);
  } else if (msg.method === 'Runtime.consoleAPICalled' && msg.params.type === 'error') {
    pageErrors.push(msg.params.args.map((a) => a.value ?? a.description ?? '').join(' '));
  }
};
function send(method, params = {}) {
  return new Promise((resolve) => {
    nextId += 1;
    pending.set(nextId, resolve);
    ws.send(JSON.stringify({ id: nextId, method, params }));
  });
}
async function js(expression) {
  const res = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (res.result?.exceptionDetails) {
    throw new Error(`${expression}\n${res.result.exceptionDetails.exception?.description || res.result.exceptionDetails.text}`);
  }
  return res.result?.result?.value;
}
async function waitFor(expression, timeout = 8000, label = expression) {
  const start = Date.now();
  while (Date.now() - start < timeout) {
    try {
      if (await js(expression)) return true;
    } catch (_) {}
    await sleep(120);
  }
  console.log(`  …tiempo agotado esperando: ${label}`);
  return false;
}
const click = (selector) => js(`(() => { const el = document.querySelector(${JSON.stringify(selector)}); if (!el) throw new Error('no existe ' + ${JSON.stringify(selector)}); el.click(); return true; })()`);
const text = (selector) => js(`(document.querySelector(${JSON.stringify(selector)})?.textContent || '').trim()`);
const count = (selector) => js(`document.querySelectorAll(${JSON.stringify(selector)}).length`);
const visible = (selector) => js(`(() => { const el = document.querySelector(${JSON.stringify(selector)}); if (!el || el.hidden) return false; const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden'; })()`);
const playerState = () => js(`({ title: document.getElementById('playerTitle').textContent.trim(), time: document.getElementById('currentTime').textContent, total: document.getElementById('totalTime').textContent, playing: document.getElementById('playerbar').classList.contains('is-playing') })`);
const key = (k, extra = {}) => js(`document.body.dispatchEvent(new KeyboardEvent('keydown', ${JSON.stringify({ key: k, bubbles: true, ...extra })}))`);
const isPlaying = () => js(`document.getElementById('playerbar').classList.contains('is-playing')`);
const lastToast = () => js(`(() => { const all = document.querySelectorAll('#toasts .toast'); return all.length ? all[all.length - 1].textContent.trim() : ''; })()`);
const toastsText = () => js(`Array.from(document.querySelectorAll('#toasts .toast')).map((t) => t.textContent.trim()).join(' | ')`);

await send('Runtime.enable');
await send('Page.enable');
await send('Emulation.setDeviceMetricsOverride', { width: 1480, height: 940, deviceScaleFactor: 1, mobile: false });

async function load(seed = null) {
  await send('Page.navigate', { url: appUrl });
  await waitFor(`document.readyState === 'complete'`);
  if (seed) {
    await js(`(() => { localStorage.clear(); ${Object.entries(seed).map(([k, v]) => `localStorage.setItem(${JSON.stringify(k)}, ${JSON.stringify(JSON.stringify(v))});`).join('')} return true; })()`);
    await send('Page.reload', { ignoreCache: true });
  }
  await waitFor(`document.getElementById('app')?.classList.contains('is-ready')`, 12000, 'arranque de la app');
  await sleep(300);
}

const seed = {
  'davusic:v1:likes': [],
  'davusic:v1:prefs': { volume: 0.4, resumeSession: false },
  'davusic:v1:playlists': [
    { id: 'pl-gustas', name: 'Me gustas tú', source: 'user', track_ids: ['demo-bajamar', 'demo-cromo'], created_at: 1 },
    { id: 'pl-likes', name: 'Me gusta · Spotify', source: 'user', track_ids: ['demo-polen'], created_at: 2 },
    { id: 'pl-mine', name: 'Mi lista', source: 'user', track_ids: ['demo-bajamar', 'demo-sal-y-miel', 'demo-cromo', 'demo-polen'], created_at: 3 },
  ],
};

console.log('\nA · Arranque y playlists tipo «Me gusta»');
await load(seed);
check('la app arranca en modo navegador', await js(`document.body.classList.contains('is-browser')`));
check('«Me gustas tú» no se fusiona con Me gusta (solo cuenta «Me gusta · Spotify»)', (await text('#likedCount')) === '1', `likedCount=${await text('#likedCount')}`);

console.log('\nB · Cola: quitar y vaciar');
await click('[data-open="playlist:pl-mine"]');
await waitFor(`document.querySelector('.detail-title')?.textContent.includes('Mi lista')`);
await click('.detail-actions [data-play-context="playlist:pl-mine"]');
await waitFor(`document.getElementById('playerTitle').textContent.trim() === 'Bajamar'`, 6000, 'empieza Bajamar');
await waitFor(`document.getElementById('playerbar').classList.contains('is-playing')`, 6000, 'sonando');
check('reproduce la playlist', await isPlaying());
if (!(await js(`document.querySelector('[data-queue-index]') !== null`))) await click('#queueBtn');
await waitFor(`document.querySelectorAll('[data-queue-index]').length === 3`, 4000, '3 en cola');
check('la cola muestra 3 canciones a continuación', (await count('[data-queue-index]')) === 3, `hay ${await count('[data-queue-index]')}`);
check('cada canción de la cola tiene botón para quitarla', (await count('[data-queue-remove]')) === 3);
const firstQueued = await text('[data-queue-index] .queue-item__copy strong');
await click('[data-queue-remove]');
await waitFor(`document.querySelectorAll('[data-queue-index]').length === 2`, 3000);
check('quitar con el botón deja 2', (await count('[data-queue-index]')) === 2);
check(`«${firstQueued}» ya no está en la cola`, !(await js(`Array.from(document.querySelectorAll('[data-queue-index] strong')).some((s) => s.textContent.trim() === ${JSON.stringify(firstQueued)})`)));
check('aviso de canción quitada', (await lastToast()).includes('fuera de la cola'), await lastToast());
await js(`(() => { const item = document.querySelector('[data-queue-index]'); item.focus(); item.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true })); return true; })()`);
await waitFor(`document.querySelectorAll('[data-queue-index]').length === 1`, 3000);
check('la tecla Supr quita la canción enfocada', (await count('[data-queue-index]')) === 1);
check('sigue sonando la actual al quitar', (await text('#playerTitle')) === 'Bajamar');
await click('[data-queue-clear]');
await waitFor(`document.querySelectorAll('[data-queue-index]').length === 0`, 3000);
check('«Vaciar» deja la cola vacía', (await count('[data-queue-index]')) === 0);
check('se muestra el estado de cola vacía', (await js(`document.getElementById('contextBody').textContent.includes('No hay nada más en la cola')`)));

console.log('\nC · Quitar de una playlist propia y deshacer');
const rowsBefore = await js(`Array.from(document.querySelectorAll('.playlist-tracklist-region [data-row-track]')).map((r) => r.dataset.rowTrack)`);
check('la playlist tiene 4 canciones', rowsBefore.length === 4, JSON.stringify(rowsBefore));
await js(`document.querySelectorAll('.playlist-tracklist-region [data-row-track]')[1].querySelector('[data-more-track]').click()`);
await waitFor(`!document.getElementById('trackMenu').hidden`, 2000);
check('el menú ofrece «Quitar de esta playlist»', await js(`!document.querySelector('[data-menu-action="remove-playlist"]').hidden`));
await click('[data-menu-action="remove-playlist"]');
await waitFor(`document.querySelectorAll('.playlist-tracklist-region [data-row-track]').length === 3`, 3000);
const rowsAfter = await js(`Array.from(document.querySelectorAll('.playlist-tracklist-region [data-row-track]')).map((r) => r.dataset.rowTrack)`);
check('la canción desaparece de la playlist', !rowsAfter.includes(rowsBefore[1]), JSON.stringify(rowsAfter));
check('se guarda en localStorage', await js(`JSON.parse(localStorage.getItem('davusic:v1:playlists')).find((p) => p.id === 'pl-mine').track_ids.length === 3`));
check('el aviso ofrece «Deshacer»', await js(`Boolean(document.querySelector('#toasts [data-undo-playlist-remove]'))`));
await click('#toasts [data-undo-playlist-remove]');
await waitFor(`document.querySelectorAll('.playlist-tracklist-region [data-row-track]').length === 4`, 3000);
const rowsUndo = await js(`Array.from(document.querySelectorAll('.playlist-tracklist-region [data-row-track]')).map((r) => r.dataset.rowTrack)`);
check('«Deshacer» la devuelve a su posición', JSON.stringify(rowsUndo) === JSON.stringify(rowsBefore), JSON.stringify(rowsUndo));
await click('[data-open="playlist:demo-playlist-noche"]');
await waitFor(`document.querySelector('.detail-title')?.textContent.includes('Frecuencias')`);
await js(`document.querySelector('.playlist-tracklist-region [data-row-track] [data-more-track]').click()`);
await waitFor(`!document.getElementById('trackMenu').hidden`, 2000);
check('en una playlist de la demo no se ofrece quitar', await js(`document.querySelector('[data-menu-action="remove-playlist"]').hidden`));
await key('Escape');

console.log('\nD · Editar nombre y descripción');
await click('[data-open="playlist:pl-mine"]');
await waitFor(`document.querySelector('.detail-title')?.textContent.includes('Mi lista')`);
await click('[data-edit-playlist="pl-mine"]');
await waitFor(`!document.getElementById('playlistModal').hidden`, 2000);
check('el modal se abre en modo edición', (await text('#playlistModalTitle')) === 'Editar playlist');
check('trae el nombre actual', (await js(`document.getElementById('playlistName').value`)) === 'Mi lista');
await js(`(() => { document.getElementById('playlistName').value = 'Mi lista renombrada'; document.getElementById('playlistDescription').value = 'Probando la edición'; document.getElementById('playlistForm').requestSubmit(); return true; })()`);
await waitFor(`document.querySelector('.detail-title')?.textContent.includes('renombrada')`, 3000);
check('el título de la playlist cambia', (await text('.detail-title')) === 'Mi lista renombrada');
check('la descripción cambia', (await text('.detail-desc')) === 'Probando la edición');
check('la barra lateral se actualiza', await js(`document.querySelector('[data-open="playlist:pl-mine"]').textContent.includes('renombrada')`));
check('las canciones no se tocan', (await count('.playlist-tracklist-region [data-row-track]')) === 4);
await click('#newPlaylistBtn');
await waitFor(`!document.getElementById('playlistModal').hidden`, 2000);
check('«Nueva playlist» vuelve al modo crear', (await text('#playlistModalTitle')) === 'Crear playlist' && (await js(`document.getElementById('playlistName').value`)) === '');
await key('Escape');

console.log('\nE · Temporizador por tiempo con fundido');
if (!(await isPlaying())) await click('#playBtn');
await waitFor(`document.getElementById('playerbar').classList.contains('is-playing')`, 6000);
check('suena antes de programar el temporizador', await isPlaying(), JSON.stringify(await playerState()));
await click('#sleepBtn');
await waitFor(`!document.getElementById('sleepMenu').hidden`, 2000);
check('el menú del temporizador se abre', await visible('#sleepMenu'));
check('ofrece 5 duraciones y «al terminar esta canción»', (await count('[data-sleep-minutes]')) === 5 && (await count('[data-sleep-track]')) === 1);
await click('[data-sleep-minutes="15"]');
check('el menú se cierra al elegir', await js(`document.getElementById('sleepMenu').hidden`));
check('el botón muestra 15 minutos', (await text('#sleepBadge')) === '15' && (await js(`document.getElementById('sleepBtn').classList.contains('is-on')`)));
await js(`(() => { window.__realNow = Date.now.bind(Date); const base = window.__realNow(); window.__offset = 15 * 60 * 1000 - 4000; Date.now = () => window.__realNow() + window.__offset; return true; })()`);
await sleep(1600);
check('en los últimos segundos la cuenta pasa a segundos', /^\ds$/.test(await text('#sleepBadge')), await text('#sleepBadge'));
check('sigue sonando durante el fundido', await isPlaying());
await js(`window.__offset += 6000`);
await waitFor(`document.getElementById('sleepBadge').hidden`, 4000, 'fin del temporizador');
check('al llegar a cero la música se pausa', !(await isPlaying()));
check('el temporizador se desactiva', await js(`document.getElementById('sleepBadge').hidden && !document.getElementById('sleepBtn').classList.contains('is-on')`));
check('aviso de pausa', (await toastsText()).includes('Temporizador: música en pausa'), await toastsText());
await js(`(() => { Date.now = window.__realNow; return true; })()`);

console.log('\nF · Temporizador «al terminar esta canción» y reinicio');
await click('#playBtn');
await waitFor(`document.getElementById('playerbar').classList.contains('is-playing')`, 5000);
const trackBefore = await text('#playerTitle');
await click('#sleepBtn');
await click('[data-sleep-track]');
check('modo «al terminar la canción» activo', (await text('#sleepBadge')) === '1');
console.log('    antes de avanzar:', JSON.stringify(await playerState()));
for (let i = 0; i < 40; i += 1) await key('ArrowRight');
await sleep(400);
console.log('    tras avanzar:', JSON.stringify(await playerState()));
await waitFor(`!document.getElementById('playerbar').classList.contains('is-playing')`, 9000, 'fin de la canción');
check('al terminar la canción se pausa', !(await isPlaying()));
check('no avanza a la siguiente', (await text('#playerTitle')) === trackBefore, await text('#playerTitle'));
check('el temporizador queda desactivado', await js(`document.getElementById('sleepBadge').hidden`));
await click('#playBtn');
await waitFor(`document.getElementById('playerbar').classList.contains('is-playing')`, 5000, 'vuelve a sonar');
check('play tras terminar vuelve a empezar la canción', (await isPlaying()) && (await text('#playerTitle')) === trackBefore);
check('empieza desde el principio', await js(`(() => { const [m, s] = document.getElementById('currentTime').textContent.split(':').map(Number); return m * 60 + s < 10; })()`), await text('#currentTime'));

console.log('\nG · Paleta, ajustes e inmersivo');
await js(`document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'p', ctrlKey: true, bubbles: true }))`);
await waitFor(`!document.getElementById('commandPalette').hidden`, 2000);
await js(`(() => { const input = document.getElementById('commandInput'); input.value = 'temporizador'; input.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
await sleep(200);
check('la paleta encuentra el temporizador', (await js(`document.getElementById('commandResults').textContent`)).includes('Temporizador de apagado'));
await js(`document.getElementById('commandInput').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))`);
await click('#settingsBtn');
await waitFor(`!document.getElementById('settingsSheet').hidden`, 2000);
check('ajustes muestra la copia de seguridad', await js(`Boolean(document.querySelector('[data-backup-export]')) && Boolean(document.querySelector('[data-backup-import]'))`));
check('en el navegador la copia está desactivada', await js(`document.querySelector('[data-backup-export]').disabled`));
check('la versión ya no está fija en el código', (await text('.settings-about__brand span')) === 'Vista previa', await text('.settings-about__brand span'));
await click('[data-close-sheet]');
await click('#immersiveBtn');
await waitFor(`!document.getElementById('immersive').hidden`, 2000);
check('el inmersivo ofrece el temporizador', await visible('#immersive [data-sleep-open]'));
await click('#immersiveMenu');
await waitFor(`!document.getElementById('trackMenu').hidden`, 2000);
const onTop = await js(`(() => { const r = document.getElementById('trackMenu').getBoundingClientRect(); const el = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2); return Boolean(el && el.closest('#trackMenu')); })()`);
check('«Más opciones» del inmersivo se ve por encima', onTop);
await key('Escape');
await key('Escape');

console.log('\nH · Actualizaciones (puente de Tauri simulado)');
// Un `window.__TAURI__` mínimo: responde a los comandos del arranque y simula
// la búsqueda, la descarga con eventos de progreso y el reinicio.
await send('Page.addScriptToEvaluateOnNewDocument', { source: `(() => {
  const listeners = {};
  const emit = (name, payload) => (listeners[name] || []).forEach((cb) => cb({ event: name, payload }));
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  window.__tauriCalls = [];
  window.__fakeUpdate = {
    current_version: '0.1.7', available: true, version: '0.2.0',
    notes: 'Novedades de prueba\\n- Actualizaciones con un botón', date: '2026-12-01T10:00:00Z',
    mode: 'install', install_kind: 'binary',
    download_url: 'https://github.com/davito-03/davusic/releases/download/v0.2.0/davusic-linux-x86_64',
    page_url: 'https://github.com/davito-03/davusic/releases/latest', asset_name: '',
  };
  const responses = {
    get_platform_info: { os: 'linux', version: '0.1.7', mobile: false, streaming: true, native_dialogs: true, mpris: true },
    load_user_state: {}, load_user_catalog: { streams: [], playlists: [] }, load_user_fonts: {},
    get_local_library: { tracks: [], albums: [], artists: [], folders: [] },
    discover_wallpapers: { themes: [], folder: '', scanned: 0, message: '' },
    get_player_state: { playing: false, position: 0, duration: 0, ended: false, track_id: '', volume: 0.78 },
    get_audio_settings: { replay_gain: 'off', crossfade_secs: 0, eq_enabled: false, eq_bands: [0, 0, 0, 0, 0], audio_device: null, youtube_codec: 'auto' },
    list_audio_devices: [],
    spotify_status: { configured: false, connected: false },
  };
  window.__TAURI__ = {
    core: {
      invoke: async (cmd, args) => {
        window.__tauriCalls.push(cmd);
        if (cmd === 'check_for_updates') return { ...window.__fakeUpdate };
        if (cmd === 'install_update') {
          for (const pct of [12, 47, 81, 100]) {
            await wait(110);
            emit('update-progress', { stage: 'download', downloaded: pct * 52000, total: 5200000 });
          }
          emit('update-progress', { stage: 'install' });
          await wait(120);
          emit('update-progress', { stage: 'done' });
          return null;
        }
        if (cmd === 'restart_after_update') { window.__restarted = true; return null; }
        if (cmd === 'open_update_download') { window.__openedUrl = args && args.url; return null; }
        return Object.prototype.hasOwnProperty.call(responses, cmd) ? JSON.parse(JSON.stringify(responses[cmd])) : null;
      },
    },
    event: { listen: async (name, cb) => { (listeners[name] = listeners[name] || []).push(cb); return () => {}; } },
  };
})();` });
await load({ 'davusic:v1:prefs': { volume: 0.4, resumeSession: false, updateAuto: false } });
check('la interfaz arranca con el puente de Tauri', await js(`document.body.classList.contains('is-tauri')`));
await click('#settingsBtn');
await waitFor(`Boolean(document.getElementById('updateSettings'))`, 3000);
check('ajustes muestra la sección de actualizaciones con la versión', (await text('#updateSettings .update-card__version')) === 'v0.1.7', await text('#updateSettings .update-card__version'));
await click('[data-update-check]');
await waitFor(`document.querySelector('#updateSettings .update-card__status')?.textContent.includes('v0.2.0')`, 4000, 'versión nueva');
check('encuentra la nueva versión', (await text('#updateSettings .update-card__status')).includes('Nueva versión disponible: v0.2.0'), await text('#updateSettings .update-card__status'));
check('el botón de ajustes avisa con un punto', await js(`document.getElementById('settingsBtn').classList.contains('has-update')`));
check('aviso con botón «Actualizar ahora»', await js(`Array.from(document.querySelectorAll('#toasts [data-update-start]')).some((b) => b.textContent.includes('Actualizar ahora'))`));
check('muestra las novedades', (await text('#updateSettings .update-notes__body')).includes('un botón'));
check('explica que se verifica la firma y se reinicia', (await text('#updateSettings .update-card__hint')).includes('firma'));
await click('#updateSettings [data-update-start]');
await waitFor(`Boolean(document.querySelector('#updateSettings .update-progress'))`, 2000, 'barra de progreso');
check('aparece la barra de progreso', await js(`Boolean(document.querySelector('#updateSettings .update-progress'))`));
await waitFor(`document.querySelector('#updateSettings .update-card__status')?.textContent.includes('%')`, 3000, 'porcentaje');
check('informa del porcentaje descargado', /\d+%/.test(await text('#updateSettings .update-card__status')), await text('#updateSettings .update-card__status'));
await waitFor(`window.__restarted === true`, 6000, 'reinicio');
check('al terminar reinicia Davusic', await js(`window.__restarted === true`));
const calls = await js(`window.__tauriCalls`);
const installAt = calls.indexOf('install_update');
check('guarda la sesión y los datos antes de instalar', installAt > 0 && calls.slice(0, installAt).includes('save_playback_session') && calls.slice(0, installAt).includes('save_user_state'), calls.join(','));
check('instala una sola vez', calls.filter((c) => c === 'install_update').length === 1);

await js(`(() => { window.__fakeUpdate = { ...window.__fakeUpdate, mode: 'download', install_kind: 'android', download_url: 'https://github.com/davito-03/davusic/releases/download/v0.2.0/davusic-android.apk' }; return true; })()`);
await load();
await click('#settingsBtn');
await waitFor(`Boolean(document.getElementById('updateSettings'))`, 3000);
await js(`(() => { window.__fakeUpdate = { ...window.__fakeUpdate, mode: 'download', install_kind: 'android', download_url: 'https://github.com/davito-03/davusic/releases/download/v0.2.0/davusic-android.apk' }; return true; })()`);
await click('[data-update-check]');
await waitFor(`Boolean(document.querySelector('#updateSettings [data-update-start]'))`, 4000);
check('en Android el botón es «Descargar APK»', (await text('#updateSettings [data-update-start]')).includes('Descargar APK'), await text('#updateSettings [data-update-start]'));
await click('#updateSettings [data-update-start]');
await waitFor(`Boolean(window.__openedUrl)`, 3000);
check('abre la descarga de la APK de la release', (await js(`window.__openedUrl`)) === 'https://github.com/davito-03/davusic/releases/download/v0.2.0/davusic-android.apk');
await click('#toasts [data-update-later]');
check('«Más tarde» recuerda la versión descartada', await js(`JSON.parse(localStorage.getItem('davusic:v1:prefs')).updateDismissed === '0.2.0'`));
await js(`(() => { window.__fakeUpdate = { ...window.__fakeUpdate, available: false, version: '0.1.7' }; return true; })()`);
await click('[data-update-check]');
await waitFor(`document.querySelector('#updateSettings .update-card__status')?.textContent.includes('última versión')`, 4000);
check('sin novedades dice que es la última versión', (await text('#updateSettings .update-card__status')) === 'Tienes la última versión.');
check('y quita el aviso del botón de ajustes', !(await js(`document.getElementById('settingsBtn').classList.contains('has-update')`)));
await click('[data-update-auto-toggle]');
check('el interruptor de búsqueda automática se guarda', await js(`JSON.parse(localStorage.getItem('davusic:v1:prefs')).updateAuto === true`));

console.log('\nJ · Android: notificación multimedia y botón «atrás» (puente simulado)');
// Sobre el puente de Tauri de H: la plataforma pasa a Android, `app.onBackButtonPress`
// guarda el manejador y `window.DavusicAndroid` (MediaBridge.kt) registra lo que recibe.
await send('Page.addScriptToEvaluateOnNewDocument', { source: `(() => {
  const invoke = window.__TAURI__.core.invoke;
  window.__TAURI__.core.invoke = async (cmd, args) => {
    if (cmd === 'get_platform_info') return { os: 'android', version: '0.1.7', mobile: true, streaming: true, native_dialogs: false, mpris: false, media_controls: true };
    return invoke(cmd, args);
  };
  window.__backHandlers = [];
  window.__TAURI__.app = {
    onBackButtonPress: async (cb) => { window.__backHandlers.push(cb); return { unregister: async () => {} }; },
  };
  window.__androidUpdates = [];
  window.__androidClears = 0;
  window.DavusicAndroid = {
    update: (json) => { window.__androidUpdates.push(JSON.parse(json)); },
    clear: () => { window.__androidClears += 1; },
    moveTaskToBack: () => { window.__movedToBack = true; },
  };
})();` });
await load({ 'davusic:v1:prefs': { volume: 0.4, resumeSession: false, updateAuto: false } });
const activeView = () => js(`document.querySelector('[data-nav].is-active')?.dataset.nav || ''`);
check('arranca como Android', await js(`document.body.classList.contains('is-mobile')`));
check('registra el manejador del botón «atrás»', (await js(`window.__backHandlers.length`)) === 1);
await click('[data-open="playlist:demo-playlist-noche"]');
await waitFor(`document.querySelector('.detail-title')?.textContent.includes('Frecuencias')`, 4000, 'playlist de la demo');
await click('.detail-actions [data-play-context="playlist:demo-playlist-noche"]');
await waitFor(`window.__androidUpdates.some((u) => u.playing)`, 6000, 'notificación sonando');
const lastAndroid = () => js(`window.__androidUpdates[window.__androidUpdates.length - 1]`);
await waitFor(`document.getElementById('playerbar').classList.contains('is-playing')`, 6000, 'sonando');
const sounding = await lastAndroid();
check('la notificación recibe la canción que suena', sounding?.title === (await text('#playerTitle')) && sounding?.playing === true, JSON.stringify(sounding));
check('con duración y artista', sounding?.duration > 0 && typeof sounding?.artist === 'string', JSON.stringify(sounding));
check('no envía carátulas locales que Android no puede abrir', !/localhost|^data:/.test(sounding?.artwork || ''), sounding?.artwork);
const updatesBefore = await js(`window.__androidUpdates.length`);
await sleep(1500);
check('no repite el estado en cada sondeo', (await js(`window.__androidUpdates.length`)) - updatesBefore <= 2, `${(await js(`window.__androidUpdates.length`)) - updatesBefore} envíos`);
await js(`window.__davusicNativeMedia({ action: 'pause' })`);
await waitFor(`!document.getElementById('playerbar').classList.contains('is-playing')`, 3000, 'pausa desde la notificación');
check('«pausa» desde la notificación pausa la música', !(await isPlaying()));
await waitFor(`window.__androidUpdates[window.__androidUpdates.length - 1]?.playing === false`, 3000);
check('y la notificación pasa a «en pausa»', (await lastAndroid())?.playing === false);
await js(`window.__davusicNativeMedia({ action: 'play' })`);
await waitFor(`document.getElementById('playerbar').classList.contains('is-playing')`, 3000, 'reanudar desde la notificación');
check('«reproducir» desde la notificación reanuda', await isPlaying());
await js(`window.__davusicNativeMedia({ action: 'next' })`);
await waitFor(`window.__androidUpdates[window.__androidUpdates.length - 1]?.title !== ${JSON.stringify(sounding?.title || '')}`, 4000, 'siguiente');
check('«siguiente» desde la notificación cambia de canción', (await lastAndroid())?.title !== sounding?.title, JSON.stringify(await lastAndroid()));
await click('#settingsBtn');
await waitFor(`!document.getElementById('settingsSheet').hidden`, 2000);
await js(`window.__backHandlers[0]()`);
check('«atrás» cierra los ajustes', await js(`document.getElementById('settingsSheet').hidden`));
await click('[data-nav="home"]');
await click('[data-nav="library"]');
await waitFor(`document.querySelector('[data-nav="library"]').classList.contains('is-active')`, 2000);
await js(`window.__backHandlers[0]()`);
check('«atrás» vuelve a la vista anterior', (await activeView()) === 'home', await activeView());
check('sin salir de la app', !(await js(`Boolean(window.__movedToBack)`)));
// Vacía el historial de vistas (playlist → Inicio → Biblioteca) hasta el principio.
for (let i = 0; i < 5 && !(await js(`document.getElementById('navBack').disabled`)); i += 1) await js(`window.__backHandlers[0]()`);
check('el historial queda al principio sin salir', !(await js(`Boolean(window.__movedToBack)`)));
if ((await activeView()) !== 'home') await js(`window.__backHandlers[0]()`);
check('desde cualquier vista acaba en Inicio', (await activeView()) === 'home', await activeView());
await js(`window.__backHandlers[0]()`);
check('en Inicio, «atrás» deja Davusic en segundo plano', await js(`window.__movedToBack === true`));
check('sin cortar la música', await isPlaying());
await click('[data-nav="library"]');
await waitFor(`document.querySelector('[data-nav="library"]').classList.contains('is-active')`, 2000);
await js(`window.dispatchEvent(new MouseEvent('mouseup', { button: 3, bubbles: true }))`);
check('el botón lateral del ratón también vuelve atrás', (await activeView()) === 'home', await activeView());
await js(`window.dispatchEvent(new MouseEvent('mouseup', { button: 4, bubbles: true }))`);
check('y el de adelante avanza', (await activeView()) === 'library', await activeView());
await key('ArrowLeft', { altKey: true });
check('Alt + ← vuelve atrás', (await activeView()) === 'home', await activeView());

console.log('\nK · Abrir archivos con Davusic (puente simulado)');
// Escritorio otra vez: Davusic se lanzó con un archivo («Abrir con»).
await send('Page.addScriptToEvaluateOnNewDocument', { source: `(() => {
  delete window.DavusicAndroid;
  delete window.__TAURI__.app;
  const invoke = window.__TAURI__.core.invoke;
  window.__playRequests = [];
  window.__TAURI__.core.invoke = async (cmd, args) => {
    if (cmd === 'get_platform_info') return { os: 'linux', version: '0.1.7', mobile: false, streaming: true, native_dialogs: true, mpris: true, media_controls: true };
    if (cmd === 'take_launch_paths') return ['/home/yo/Música/Abierta.flac'];
    if (cmd === 'open_audio_files') return [{ id: 'local-abierta', title: 'Canción abierta', artist: 'Artista suelto', album: 'Single', duration: 61, path: args.paths[0], format: 'FLAC' }];
    if (cmd === 'play_track') { window.__playRequests.push(args.request); return { duration: 61, playing: true }; }
    return invoke(cmd, args);
  };
})();` });
await load({ 'davusic:v1:prefs': { volume: 0.4, resumeSession: false, updateAuto: false } });
await waitFor(`document.getElementById('playerTitle').textContent.trim() === 'Canción abierta'`, 6000, 'archivo abierto');
check('reproduce el archivo con el que se abrió Davusic', (await text('#playerTitle')) === 'Canción abierta', await text('#playerTitle'));
check('lo pide al motor nativo por su ruta', await js(`window.__playRequests.some((r) => r.path === '/home/yo/Música/Abierta.flac' && r.title === 'Canción abierta')`));
check('avisa de lo que suena', (await toastsText()).includes('Canción abierta'), await toastsText());
check('sin añadir su carpeta a la biblioteca', !(await js(`window.__tauriCalls.includes('add_folder_path')`)));

console.log('\nL · iOS: la cola sigue con el WebView suspendido (puente simulado)');
await send('Page.addScriptToEvaluateOnNewDocument', { source: `(() => {
  const invoke = window.__TAURI__.core.invoke;
  window.__upcoming = [];
  window.__TAURI__.core.invoke = async (cmd, args) => {
    if (cmd === 'get_platform_info') return { os: 'ios', version: '0.1.7', mobile: true, streaming: true, native_dialogs: false, mpris: false, media_controls: true };
    if (cmd === 'take_launch_paths') return ['/m/uno.flac', '/m/dos.flac', '/m/tres.flac'];
    if (cmd === 'open_audio_files') return args.paths.map((path, i) => ({ id: 'local-' + i, title: 'Pista ' + (i + 1), artist: 'Artista', album: 'Álbum', duration: 120, path }));
    if (cmd === 'set_upcoming_tracks') { window.__upcoming.push(args.requests.map((r) => r.id)); return null; }
    return invoke(cmd, args);
  };
})();` });
await load({ 'davusic:v1:prefs': { volume: 0.4, resumeSession: false, updateAuto: false } });
await waitFor(`window.__upcoming.length > 0`, 6000, 'lista para el motor');
const upcomingNow = () => js(`window.__upcoming[window.__upcoming.length - 1]`);
check('el motor recibe lo que viene después, en orden', JSON.stringify(await upcomingNow()) === JSON.stringify(['local-1', 'local-2']), JSON.stringify(await upcomingNow()));
await click('#repeatBtn');
await waitFor(`JSON.stringify(window.__upcoming[window.__upcoming.length - 1]) === JSON.stringify(['local-1', 'local-2', 'local-0', 'local-1', 'local-2', 'local-0'])`, 3000, 'repetir todo');
check('con «repetir todo» la lista da la vuelta', JSON.stringify(await upcomingNow()) === JSON.stringify(['local-1', 'local-2', 'local-0', 'local-1', 'local-2', 'local-0']), JSON.stringify(await upcomingNow()));
await click('#repeatBtn');
await waitFor(`(window.__upcoming[window.__upcoming.length - 1] || []).every((id) => id === 'local-0')`, 3000, 'repetir una');
check('con «repetir una» repite la actual', (await upcomingNow()).length > 0 && (await upcomingNow()).every((id) => id === 'local-0'), JSON.stringify(await upcomingNow()));

console.log('\nI · Errores de la página');
check('sin excepciones de JavaScript', pageErrors.length === 0, pageErrors.join(' || '));

console.log(`\nResultado: ${passes} correctas, ${failures} fallidas`);
ws.close();
process.exit(failures ? 1 : 0);
