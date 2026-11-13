// Puente Tauri ↔ renderer. Reemplaza a electron/preload.js cuando la app corre
// dentro de Tauri; en Electron (o en un navegador) no hace nada.
//
// El objeto `window.hardLauncher` sale de tauriBridge.generated.js, que es una
// copia automática del literal de preload.js. Acá solo se implementa lo que ese
// literal necesita: `ipcRenderer` (sobre el comando `ipc` de Rust) y `webUtils`.
//
// Además cubre tres cosas que Electron hacía solo y Tauri no:
//   1. Arrastrar la ventana desde la barra de título (-webkit-app-region).
//   2. Errores de invoke con `.message` (como los de Electron).
//   3. Soltar archivos del sistema sobre la ventana, con su ruta en disco.

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { buildApi } from './tauriBridge.generated.js';

const IN_TAURI = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

// ---------------------------------------------------------------------------
// ipcRenderer
// ---------------------------------------------------------------------------

function toError(e) {
  if (e instanceof Error) return e;
  return new Error(typeof e === 'string' ? e : JSON.stringify(e));
}

function makeIpcRenderer() {
  // listener → { unlisten: Promise<() => void> }. `listen` de Tauri es asíncrono
  // pero `on` de Electron es síncrono, así que se guarda la promesa y
  // removeListener la resuelve cuando haga falta.
  const subs = new Map();

  return {
    invoke: async (channel, ...args) => {
      try {
        return await invoke('ipc', { channel, args });
      } catch (e) {
        // Tauri rechaza con un string; el renderer espera `err.message`.
        throw toError(e);
      }
    },
    on(channel, listener) {
      const unlisten = listen(channel, (event) => listener({}, event.payload));
      subs.set(listener, unlisten);
    },
    removeListener(_channel, listener) {
      const unlisten = subs.get(listener);
      if (!unlisten) return;
      subs.delete(listener);
      unlisten.then((fn) => fn()).catch(() => {});
    },
  };
}

// ---------------------------------------------------------------------------
// Arrastrar la ventana
// ---------------------------------------------------------------------------
// Tauri no entiende `-webkit-app-region`. La zona arrastrable es .titlebar
// excepto lo que theme.css marca como `no-drag`. Si cambias esas clases en el
// CSS, actualiza esta lista.

const TITLEBAR = '.titlebar';
const TITLEBAR_NO_DRAG = '.titlebar-controls, .titlebar-status';

function installWindowDrag(ipcRenderer) {
  document.addEventListener('mousedown', (e) => {
    if (e.button !== 0 || !(e.target instanceof Element)) return;
    if (!e.target.closest(TITLEBAR) || e.target.closest(TITLEBAR_NO_DRAG)) return;

    if (e.detail === 2) {
      // Doble clic en la barra: maximizar/restaurar, como una ventana normal.
      ipcRenderer.invoke('window:toggleMaximize').catch(() => {});
    } else {
      getCurrentWindow().startDragging().catch(() => {});
    }
  });
}

// ---------------------------------------------------------------------------
// Archivos soltados desde el sistema
// ---------------------------------------------------------------------------
// Rust avisa con `files:drag` (ver src-tauri/src/dragdrop.rs). Acá se vuelve a
// armar lo que el webview habría disparado en Electron: dragenter / dragover /
// dragleave / drop con `dataTransfer.files`, para que los handlers de React
// (InstanceDetailView, InstanceIconPicker, IconStudioModal) no cambien.

const IMAGE_MIME = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  bmp: 'image/bmp',
};

// File → ruta absoluta (lo que en Electron daba webUtils.getPathForFile).
const pathByFile = new WeakMap();

const basename = (p) => p.split(/[\\/]/).pop() || p;
const extension = (name) => (name.includes('.') ? name.split('.').pop().toLowerCase() : '');

function makeFile(path, bytes) {
  const name = basename(path);
  const file = new File(bytes ? [bytes] : [], name, { type: IMAGE_MIME[extension(name)] || '' });
  pathByFile.set(file, path);
  return file;
}

// Las imágenes se leen de verdad (los selectores de ícono las decodifican); el
// resto va vacío y solo lleva su ruta, porque Rust es quien lo copia.
async function loadFile(path) {
  if (!IMAGE_MIME[extension(basename(path))]) return makeFile(path);
  try {
    return makeFile(path, await invoke('read_dropped_file', { path }));
  } catch (e) {
    console.warn('[tauriBridge] No se pudo leer la imagen soltada:', e);
    return makeFile(path);
  }
}

function fakeDataTransfer(files) {
  return {
    types: ['Files'],
    files,
    items: files.map((f) => ({ kind: 'file', type: f.type, getAsFile: () => f })),
    dropEffect: 'copy',
    effectAllowed: 'all',
    getData: () => '',
    setData: () => {},
  };
}

// Se usa un Event común con las propiedades de un DragEvent: construir
// DataTransfer/DragEvent reales falla en algunos WebKit antiguos, y React solo
// lee estas propiedades.
function fire(target, type, dataTransfer, x, y, relatedTarget) {
  const event = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperties(event, {
    dataTransfer: { value: dataTransfer },
    clientX: { value: x },
    clientY: { value: y },
    relatedTarget: { value: relatedTarget ?? null },
  });
  target.dispatchEvent(event);
}

function installFileDrop() {
  let placeholders = []; // Files vacíos con nombre, solo para dragenter/dragover
  let current = null; // elemento bajo el cursor durante el arrastre

  // Equivale a lo que hace el navegador al cruzar elementos: dragleave en el
  // que se deja, dragenter en el nuevo. Los contadores de React dependen de
  // que estén balanceados.
  const moveTo = (target, dt, x, y) => {
    if (target === current) return;
    if (current) fire(current, 'dragleave', dt, x, y, target);
    if (target) fire(target, 'dragenter', dt, x, y, current);
    current = target;
  };

  listen('files:drag', async ({ payload }) => {
    const { kind, paths = [], x, y } = payload;

    if (kind === 'leave') {
      if (current) fire(current, 'dragleave', fakeDataTransfer(placeholders), 0, 0, null);
      current = null;
      placeholders = [];
      return;
    }

    if (kind === 'enter') placeholders = paths.map((p) => makeFile(p));
    const target = document.elementFromPoint(x, y);
    if (!target) return;

    if (kind === 'enter' || kind === 'over') {
      const dt = fakeDataTransfer(placeholders);
      moveTo(target, dt, x, y);
      fire(target, 'dragover', dt, x, y, null);
      return;
    }

    if (kind === 'drop') {
      const files = await Promise.all(paths.map(loadFile));
      const dt = fakeDataTransfer(files);
      const dropTarget = document.elementFromPoint(x, y) || target;
      moveTo(dropTarget, dt, x, y);
      fire(dropTarget, 'drop', dt, x, y, null);
      current = null;
      placeholders = [];
    }
  });
}

// ---------------------------------------------------------------------------
// Instalación
// ---------------------------------------------------------------------------

if (IN_TAURI && !window.hardLauncher) {
  const ipcRenderer = makeIpcRenderer();
  const webUtils = { getPathForFile: (file) => pathByFile.get(file) || '' };

  window.hardLauncher = buildApi(ipcRenderer, webUtils);
  installWindowDrag(ipcRenderer);
  installFileDrop();
}
