# Publicar una versión (Tauri)

Un tag `vX.Y.Z` dispara `.github/workflows/release.yml`, que compila el
instalador de Windows (NSIS) y los de Linux (`.deb` y AppImage), los sube a un
Release de GitHub y, si hay clave de firma, publica también `latest.json`
(lo que consulta el launcher para actualizarse solo).

## Una sola vez: la clave de firma

Las actualizaciones automáticas se verifican con una firma: el launcher solo
instala lo que esté firmado con tu clave.

1. Generá el par de claves (te pide una contraseña):
   ```
   npx tauri signer generate -w %USERPROFILE%\.tauri\hardlauncher.key
   ```
   (en Linux/macOS: `-w ~/.tauri/hardlauncher.key`). Crea dos archivos:
   `hardlauncher.key` (**privada**) y `hardlauncher.key.pub` (pública).
2. Pegá el contenido de `hardlauncher.key.pub` en
   `src-tauri/tauri.conf.json`, en `plugins.updater.pubkey`, y subí ese cambio.
3. En GitHub: **Settings → Secrets and variables → Actions → New repository
   secret**, y creá estos dos:
   - `TAURI_SIGNING_PRIVATE_KEY`: el contenido completo de `hardlauncher.key`.
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`: la contraseña que elegiste.

> **Guardá `hardlauncher.key` y su contraseña en un lugar seguro (copia
> aparte) y no la subas nunca al repo.** Si se pierde, los launchers ya
> instalados no podrán recibir más actualizaciones automáticas: habría que
> reinstalar a mano.

Hasta que hagas esto, el launcher igual avisa de versiones nuevas (con un
botón para descargarlas desde GitHub), pero no se instala solo.

## Cada versión nueva

1. Cambiá `"version"` en `package.json` (es la única fuente: Tauri la lee de ahí).
   Podés hacerlo con `npm version 1.2.0 --no-git-tag-version`.
2. Commit y push a `main`.
3. Creá y subí el tag (tiene que coincidir con la versión):
   ```
   git tag v1.2.0
   git push origin v1.2.0
   ```
4. En la pestaña **Actions** se ve el progreso; al terminar aparece el Release
   con los instaladores.

## Compilar en tu PC (sin publicar)

```
npm run tauri build
```
Deja los instaladores en `src-tauri/target/release/bundle/`. No necesita la
clave de firma.

## Notas

- **Primera versión Tauri:** los launchers instalados con Electron buscaban
  `latest.yml` / `latest-linux.yml`, que Tauri no publica; por eso esa
  primera versión hay que instalarla a mano una vez. Los datos (instancias,
  cuentas, ajustes) se conservan: es la misma carpeta de datos. Conviene
  desinstalar el launcher viejo para no tener dos accesos directos.
- **Linux:** la actualización automática solo funciona con el AppImage. Con
  el `.deb` el launcher avisa y abre la página del Release.
- **Windows:** el instalador no está firmado digitalmente (SmartScreen puede
  avisar). La firma de esta guía es solo para las actualizaciones.
