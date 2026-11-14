# Hard Launcher en Tauri (migración en curso)

El proceso principal pasa de Electron (`electron/main.js`) a Rust. El renderer
React se conserva: `window.hardLauncher` sigue existiendo, pero ahora lo arma
`src/renderer/tauriBridge.js`, que manda cada llamada al comando `ipc` de Rust.

## Requisitos

- Rust estable (≥ 1.77) y Node.
- Windows: WebView2 (viene con Windows 11; el instalador lo trae para 10).
- Linux: `libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libsoup-3.0-dev`.

## Comandos

```bash
npm install
npm run tauri:dev      # genera el puente, levanta Vite y abre la app
npm run tauri:build    # instalador (NSIS / deb / AppImage)
npm run ipc:coverage   # qué canales IPC ya están en Rust y cuáles faltan
```

Electron sigue funcionando con `npm run dev` mientras dura la migración.

## Cómo migrar un canal

1. Mira `npm run ipc:coverage` y elige uno.
2. Agrega su brazo al `match` de `dispatch` en `src/ipc.rs` (mismo nombre de
   canal que en Electron, mismos argumentos y mismo valor de retorno).
3. Si el canal manda eventos al renderer (`webContents.send`), emítelos con
   `app.emit("mismo:nombre", payload)`.

`src/renderer/tauriBridge.generated.js` se regenera solo desde
`electron/preload.js`: no lo edites a mano.

## Estado

| Etapa | Estado |
| --- | --- |
| 1. Base Tauri, ventanas, splash, bandeja, puente, drag & drop | listo |
| 2. Núcleo del juego (versiones, Java, descargas, loaders, lanzamiento, ajustes, instancias) | listo (ver notas) |
| 3. Cuentas | pendiente |
| 4. Modrinth y modpacks | pendiente |
| 5. Importadores y mundos | pendiente |
| 6. Extras (ping, Discord RPC, updater, presencia, menú de bandeja propio) | pendiente |

### Notas de la etapa 2

- Comparte datos con la versión Electron: mismas carpetas (`config/`, `game/`,
  `runtimes/`, `instances/`) y mismos `.json`. La carpeta se detecta sola
  (`hard-launcher` o `Hard Launcher` dentro de la carpeta de configuración del
  sistema); `HARD_LAUNCHER_DATA_DIR` la fuerza.
- `game:launch` con cuenta **premium** falla con un mensaje claro si el token
  venció: la renovación y el login de Microsoft llegan en la etapa 3.
- Los efectos secundarios de `settings:update` (Discord, ícono por color de
  acento, "iniciar con el sistema") y el estado de Discord al jugar se migran
  en la etapa 6; el valor sí se guarda.
- Mejoras respecto al JS: el classpath sale en el orden del JSON de la versión
  (antes dependía de qué descarga terminaba primero) y las reglas `os: osx`
  ahora sí aplican en macOS.
- Tests: `cargo test --lib` (servidor HTTP local para descargas, loaders y Java;
  lanzamiento real con un `java` de mentira). Los argumentos de lanzamiento se
  comparan contra los que arma `src/core/launcher.js`:
  `node scripts/golden-launch.cjs` regenera `src-tauri/tests/golden/`.

Mientras un canal no esté migrado, la app abre pero esa función falla con
`Canal IPC aún no migrado a Rust: <canal>`.
