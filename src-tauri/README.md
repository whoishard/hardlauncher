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
| 3. Cuentas (offline, login y renovación de Microsoft, skins, caras) | listo (ver notas) |
| 4. Modrinth y modpacks | listo (ver notas) |
| 5. Importadores, archivos y mundos | listo (ver notas) |
| 6. Canales restantes: ping de servidores, servidores recomendados, presencia online, buscador de actualizaciones, modo seguro | listo (ver notas) |
| 7. Extras de escritorio: Discord Rich Presence, menú de bandeja propio, `app.db` de Modrinth App, efectos de `settings:update` | listo (ver notas) |

### Notas de la etapa 2

- Comparte datos con la versión Electron: mismas carpetas (`config/`, `game/`,
  `runtimes/`, `instances/`) y mismos `.json`. La carpeta se detecta sola
  (`hard-launcher` o `Hard Launcher` dentro de la carpeta de configuración del
  sistema); `HARD_LAUNCHER_DATA_DIR` la fuerza.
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

### Notas de la etapa 3

- Login de Microsoft: ventana propia (500×650) con la página oficial; en cuanto
  Microsoft redirige a la URL de retorno se corta la navegación y se toma el
  `code`. La sesión de esa ventana se recuerda en `msauth-webview/` (en macOS la
  guarda el sistema). Después: OAuth → Xbox Live → XSTS → Minecraft Services,
  con soporte de Game Pass y mensajes claros para los errores de Xbox.
- `msmcToken` se guarda con el mismo formato que msmc: las sesiones iniciadas en
  Electron se renuevan acá sin volver a loguearse (y al revés).
- `game:launch` renueva el token antes de lanzar si falta menos de una hora.
- Caché de caras (`account-faces.json`) y precarga al arrancar. El reintento
  rápido por `X-Storage-Type` de Crafatar no se portó: ya era código inerte.
- Para probar sin Microsoft: en compilaciones de desarrollo,
  `HARD_LAUNCHER_AUTH_TEST_BASE=http://127.0.0.1:PUERTO` manda todo el login a
  un servidor local (en producción se ignora).

### Notas de la etapa 4

- `modrinth.rs`: mismo comportamiento que modrinthApi.js (4 pedidos a la vez, los
  interactivos pasan al frente de la fila, reintento ante 429 con `Retry-After`,
  caché de 5 min con deduplicación de pedidos en vuelo).
- `content.rs` (instalar con dependencias obligatorias, actualizar, cambiar de
  versión, congelar, activar/desactivar, escanear disco, plan de cambio de
  versión de la instancia), `archive.rs` (.mrpack, CurseForge `.zip`, `.hlpack`),
  `jobs.rs` (tareas en segundo plano con `jobs:update` limitado a ~8/s) y
  `ziputil.rs` (extracción con protección zip-slip).
- Mejora respecto de Electron: las rutas de un `.mrpack` que intenten salirse
  de la carpeta de la instancia se rechazan.
- Pendiente de la etapa 5: importar `.zip` de instancias de otros launchers
  (Prism/MultiMC/CurseForge...) y `instances:startImportSelected`; ahora dan un
  error explícito.

### Notas de la etapa 5

- `files.rs`: explorador y editor de archivos de la instancia, capturas, tamaño
  (con caché de 15 s), duplicar instancia y `storage:*`. Las rutas se validan
  sin salirse de la carpeta de la instancia (en capturas ahora también se
  rechaza una carpeta hermana con prefijo parecido, que en Electron pasaba).
- `launchers.rs`: Prism, MultiMC, PolyMC, CurseForge y Modrinth App (perfiles
  con `profile.json`); copia con 4 hilos y también importa `.zip` de instancias.
  **Falta:** los perfiles de Modrinth App que solo están en `app.db` (SQLite);
  se leen en la etapa 7. Si hay un `app.db` y no
  se encontró nada, el diagnóstico lo dice.
- `nbt.rs` + `worlds.rs`: listar, importar (carpeta o .zip), duplicar, renombrar,
  cambiar ajustes de `level.dat`, borrar y exportar para servidor.

### Notas de la etapa 6

Con esto los 99 canales IPC del renderer están en Rust (`npm run ipc:coverage`).

- `serverping.rs`: Server List Ping por TCP (timeout 4 s), MOTD con códigos §
  y componentes JSON, favicon y latencia.
- `servers.rs`: lista fija de servidores recomendados y "agregar a todas las
  instancias" (edita `servers.dat` con `nbt.rs`, sin duplicar por `ip`).
- `presence.rs`: contador online por Supabase Realtime (websocket Phoenix con
  rustls) y ping HTTP cada 15 s; reintenta solo con espera creciente.
- `session.rs`: `session-marker.json` compatible con Electron. Si la sesión
  anterior no cerró limpio o el modo seguro está activo, se arranca sin GPU
  (`--disable-gpu` en WebView2; `WEBKIT_DISABLE_COMPOSITING_MODE` en Linux).
- `updater.rs`: ver la etapa 8 (actualización automática firmada, con aviso
  manual como respaldo).

### Notas de la etapa 7

- `discord.rs`: Rich Presence hablando el protocolo IPC de Discord a mano
  (socket Unix / named pipe, sin librerías), con reintento cada 15 s. Muestra la
  instancia, la cuenta y, al entrar a un server, su dirección (se detecta por el
  log del juego, igual que en Electron).
- `tray.rs` + `public/tray/trayMenu.html`: en Windows y macOS el clic en el ícono
  abre el popup propio. **En Linux** los íconos de bandeja no informan dónde se
  hizo clic, así que usa un menú nativo con las mismas opciones. El ícono de la
  bandeja y de la ventana siguen el color de acento.
- `desktop.rs`: efectos de `settings:update` (Discord, acento, iniciar con el
  sistema vía `tauri-plugin-autostart`; no hace nada en `tauri dev`).
- `modrinthdb.rs`: lee `app.db` de Modrinth App con SQLite (`rusqlite`,
  compilado dentro del binario) y lo conecta al importador.
- **No portado:** el ícono del acceso directo del escritorio de Windows según el
  acento (era un parche del instalador de Electron; con NSIS el instalador
  define su propio ícono).

### Notas de la etapa 8: empaquetado y releases

- Instaladores con el bundler de Tauri: NSIS en Windows (por usuario, sin
  permisos de administrador) y `.deb` + AppImage en Linux. El `.deb` pesa ~6 MB.
- `updater.rs` usa `tauri-plugin-updater`: baja el instalador firmado, verifica
  la firma y ofrece "Reiniciar ahora". Si no hay clave pública configurada, si es
  un `.deb`, o si falla, cae al aviso "manual" (consulta GitHub y abre la
  Release). Para activarlo: `PUBLICAR-ACTUALIZACIONES.md`.
- `.github/workflows/release.yml` compila con `tauri-action` en Windows y
  Ubuntu 22.04 al subir un tag `vX.Y.Z` y publica `latest.json` si hay clave.
- La versión sale de `package.json` (`tauri.conf.json` la lee de ahí).

Mientras un canal no esté migrado, la app abre pero esa función falla con
`Canal IPC aún no migrado a Rust: <canal>`.


### Etapa 9: Electron fuera del repo

Se eliminaron `electron/`, `src/api`, `src/auth`, `src/core`, `src/store`, el
generador del puente y el test dorado en Node. Quedan:

- `src/renderer/tauriBridge.generated.js`: ahora es la API `window.hardLauncher`
  escrita a mano (antes se generaba desde el preload). Un método nuevo necesita su
  brazo en `dispatch()` de `ipc.rs`; `npm run ipc:coverage` avisa si falta alguno.
- `src-tauri/tests/golden/launch_cases.json`: los casos del test de lanzamiento,
  generados una vez con el `launcher.js` original y ya fijos.
- La versión de Electron sigue en el historial de git (etiqueta `v1.1.6`).
