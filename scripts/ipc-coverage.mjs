// Muestra qué canales IPC que usa el renderer ya existen en Rust y cuáles faltan.
//
// Uso: node scripts/ipc-coverage.mjs

import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const preload = readFileSync(join(root, 'src/renderer/tauriBridge.generated.js'), 'utf8');
const ipcRs = readFileSync(join(root, 'src-tauri/src/ipc.rs'), 'utf8');

// Llamadas del renderer → main: ipcRenderer.invoke('canal', ...)
const invokes = new Set([...preload.matchAll(/ipcRenderer\.invoke\(\s*'([^']+)'/g)].map((m) => m[1]));
// Eventos main → renderer: ipcRenderer.on('canal', ...)
const events = new Set([...preload.matchAll(/ipcRenderer\.on\(\s*'([^']+)'/g)].map((m) => m[1]));

// Brazos del match de dispatch(): "canal" => ... (puede haber varios con `|`).
const dispatchBody = ipcRs.slice(ipcRs.indexOf('fn dispatch'));
const done = new Set();
for (const m of dispatchBody.matchAll(/^\s*((?:"[^"]+"\s*\|?\s*)+)=>/gm)) {
  for (const c of m[1].matchAll(/"([^"]+)"/g)) done.add(c[1]);
}

const byArea = new Map();
for (const ch of [...invokes].sort()) {
  const area = ch.split(':')[0];
  if (!byArea.has(area)) byArea.set(area, { done: [], todo: [] });
  byArea.get(area)[done.has(ch) ? 'done' : 'todo'].push(ch);
}

let nDone = 0;
for (const [area, { done: d, todo }] of byArea) {
  nDone += d.length;
  const mark = todo.length === 0 ? '✔' : d.length === 0 ? '·' : '◐';
  console.log(`${mark} ${area.padEnd(20)} ${d.length}/${d.length + todo.length}`);
  for (const ch of todo) console.log(`     falta  ${ch}`);
}

console.log(`\nLlamadas migradas a Rust: ${nDone}/${invokes.size}`);
console.log(`Eventos hacia el renderer que Rust debe emitir (${events.size}): ${[...events].sort().join(', ')}`);

const unknown = [...done].filter((c) => !invokes.has(c));
if (unknown.length) {
  console.log(`\nAviso: canales en ipc.rs que el preload no usa: ${unknown.join(', ')}`);
}
