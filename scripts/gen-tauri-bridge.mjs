// Genera src/renderer/tauriBridge.generated.js a partir de electron/preload.js.
//
// El objeto `window.hardLauncher` se define UNA sola vez, en preload.js. Este
// script copia ese literal tal cual dentro de una función que recibe un
// `ipcRenderer` y un `webUtils` falsos (los implementa tauriBridge.js sobre
// Tauri). Así, agregar un método nuevo al preload lo hace aparecer en Tauri sin
// tocar nada más. Se ejecuta solo en `tauri dev` / `tauri build`.
//
// Uso: node scripts/gen-tauri-bridge.mjs

import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const src = readFileSync(join(root, 'electron/preload.js'), 'utf8');

const marker = "exposeInMainWorld('hardLauncher', ";
const start = src.indexOf(marker);
if (start === -1) {
  throw new Error(`No encontré ${marker} en electron/preload.js`);
}
const end = src.lastIndexOf('});');
if (end === -1 || end < start) {
  throw new Error('No encontré el cierre "});" del objeto en electron/preload.js');
}

// `end` apunta al "}" que cierra el objeto (el ")" y ";" que siguen son de la llamada).
const body = src.slice(start + marker.length, end + 1).trimEnd();

const out = `// ARCHIVO GENERADO — no editar a mano.
// Origen: electron/preload.js  ·  Generador: scripts/gen-tauri-bridge.mjs

/* eslint-disable */
export function buildApi(ipcRenderer, webUtils) {
  return ${body};
}
`;

writeFileSync(join(root, 'src/renderer/tauriBridge.generated.js'), out);
console.log('tauriBridge.generated.js actualizado (' + body.split('\n').length + ' líneas de API)');
