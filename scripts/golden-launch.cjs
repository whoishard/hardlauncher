// Genera los casos "dorados" de src-tauri/tests/golden/launch_cases.json: corre el
// buildLaunchCommand REAL de src/core/launcher.js (con electron/axios/etc. simulados)
// sobre varias entradas y guarda los argumentos que produce. El test de Rust
// (launcher::tests::golden_*) comprueba que su port arma exactamente lo mismo.
//
//   node scripts/golden-launch.cjs
const Module = require('module');
const path = require('path');
const fs = require('fs');
const os = require('os');

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'hl-golden-'));
const stubs = {
  electron: { app: { getPath: () => tmp, getVersion: () => '0.0.0' }, shell: {}, dialog: {} },
  'electron-store': class { constructor() { this.store = {}; } get(k, d) { return d; } set() {} },
  axios: {},
  'adm-zip': class {},
  uuid: { v4: () => 'x' },
};
const origLoad = Module._load;
Module._load = function (request, ...rest) {
  if (Object.prototype.hasOwnProperty.call(stubs, request)) return stubs[request];
  return origLoad.call(this, request, ...rest);
};

const launcher = require('../src/core/launcher.js');
const settingsStore = require('../src/store/settingsStore.js');
settingsStore.getSettings = () => currentSettings;
let currentSettings;

const R = (p) => path.join('/g', p);
const vanillaModern = {
  mainClass: 'net.minecraft.client.main.Main',
  javaVersion: { component: 'java-runtime-gamma' },
  arguments: {
    jvm: [
      { rules: [{ action: 'allow', os: { name: 'osx' } }], value: ['-XstartOnFirstThread'] },
      { rules: [{ action: 'allow', os: { name: 'windows' } }], value: '-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump' },
      { rules: [{ action: 'allow', os: { arch: 'x86' } }], value: '-Xss1M' },
      '-Djava.library.path=${natives_directory}',
      '-Dminecraft.launcher.brand=${launcher_name}',
      '-Dminecraft.launcher.version=${launcher_version}',
      '-cp',
      '${classpath}',
    ],
    game: [
      '--username', '${auth_player_name}', '--version', '${version_name}', '--gameDir', '${game_directory}',
      '--assetsDir', '${assets_root}', '--assetIndex', '${assets_index_name}', '--uuid', '${auth_uuid}',
      '--accessToken', '${auth_access_token}', '--clientId', '${clientid}', '--xuid', '${auth_xuid}',
      '--userType', '${user_type}', '--versionType', '${version_type}',
      { rules: [{ action: 'allow', features: { is_demo_user: true } }], value: '--demo' },
      { rules: [{ action: 'allow', features: { has_custom_resolution: true } }], value: ['--width', '${resolution_width}', '--height', '${resolution_height}'] },
      { rules: [{ action: 'allow', features: { has_quick_plays_support: true } }], value: ['--quickPlayPath', '${quickPlayPath}'] },
      { rules: [{ action: 'allow', features: { is_quick_play_singleplayer: true } }], value: ['--quickPlaySingleplayer', '${quickPlaySingleplayer}'] },
      { rules: [{ action: 'allow', features: { is_quick_play_multiplayer: true } }], value: ['--quickPlayMultiplayer', '${quickPlayMultiplayer}'] },
    ],
  },
};
const vanillaLegacy = {
  mainClass: 'net.minecraft.client.main.Main',
  minecraftArguments: '--username ${auth_player_name} --version ${version_name} --gameDir ${game_directory} --assetsDir ${assets_root} --assetIndex ${assets_index_name} --uuid ${auth_uuid} --accessToken ${auth_access_token} --userType ${user_type} --versionType ${version_type}',
};
const forgeProfile = {
  mainClass: 'cpw.mods.bootstraplauncher.BootstrapLauncher',
  arguments: {
    jvm: ['-DignoreList=bootstraplauncher,${version_name}.jar', '-DlibraryDirectory=${library_directory}', '-DlegacyClassPath=${classpath}'],
    game: ['--launchTarget', 'forgeclient', '--fml.forgeVersion', '47.2.0'],
  },
};
const offline = { id: 'offline-x', type: 'offline', username: 'Hard', uuid: '11111111-2222-3333-4444-555555555555', accessToken: 'tok' };
const premium = { id: 'p', type: 'premium', username: 'Prem', uuid: 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee', accessToken: 'ms-token', xuid: '123', clientId: 'cid' };
const baseSettings = {
  defaultMemoryMin: 1024, defaultMemoryMax: 4096, defaultResolutionWidth: 854, defaultResolutionHeight: 480, defaultFullscreen: false,
};
const baseInstance = {
  id: 'i1', name: 'Test', mcVersion: '1.20.1', versionType: 'release', loader: 'vanilla', loaderVersion: null,
  memoryMin: 512, memoryMax: 2048, jvmArgs: '-XX:+UseG1GC  -Dfoo=bar', resolutionWidth: 1280, resolutionHeight: 720,
  customWindow: false, fullscreen: false, customMemory: false, customJvmArgs: false, dir: '/inst/Test',
};
const install = (details) => ({
  versionDetails: details,
  classpath: [R('versions/1.20.1/1.20.1.jar'), R('libraries/org/ow2/asm/asm/9.3/asm-9.3.jar'), R('libraries/com/mojang/brigadier/1.1.8/brigadier-1.1.8.jar'), R('libraries/org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1-natives-linux.jar')],
  nativesDir: R('versions/1.20.1/natives'), assetsDir: R('assets'), assetIndexId: '5', gameRoot: R('.'),
});

const cases = [
  { name: 'vanilla moderno, offline, ajustes globales', instance: baseInstance, account: offline, settings: baseSettings, details: vanillaModern },
  { name: 'vanilla moderno, premium, memoria y JVM propios', instance: { ...baseInstance, customMemory: true, customJvmArgs: true, customWindow: true, fullscreen: true }, account: premium, settings: baseSettings, details: vanillaModern },
  { name: 'versión vieja con minecraftArguments', instance: { ...baseInstance, mcVersion: '1.8.9', versionType: 'release' }, account: offline, settings: baseSettings, details: vanillaLegacy },
  { name: 'directConnect con quick play, puerto no estándar', instance: baseInstance, account: offline, settings: baseSettings, details: vanillaModern, directConnect: { host: 'mc.example.com', port: 25570 } },
  { name: 'directConnect con puerto por defecto', instance: baseInstance, account: offline, settings: baseSettings, details: vanillaModern, directConnect: { host: 'arefy.net', port: 25565 } },
  { name: 'directConnect en versión vieja usa --server/--port', instance: baseInstance, account: offline, settings: baseSettings, details: vanillaLegacy, directConnect: { host: 'arefy.net' } },
  { name: 'quick play singleplayer', instance: baseInstance, account: offline, settings: baseSettings, details: vanillaModern, quickPlay: 'Mi Mundo' },
  { name: 'quick play singleplayer en versión vieja', instance: baseInstance, account: offline, settings: baseSettings, details: vanillaLegacy, quickPlay: 'Mi Mundo' },
  { name: 'forge: perfil pisa main class, suma args y reemplaza librerías', instance: { ...baseInstance, loader: 'forge', loaderVersion: '47.2.0' }, account: offline, settings: baseSettings, details: vanillaModern,
    loaderProfile: forgeProfile, loaderLibraries: [R('libraries/org/ow2/asm/asm/9.5/asm-9.5.jar'), R('libraries/net/minecraftforge/fmlloader/1.20.1-47.2.0/fmlloader-1.20.1-47.2.0.jar')] },
  { name: 'fabric: main class y librerías extra', instance: { ...baseInstance, loader: 'fabric' }, account: offline, settings: baseSettings, details: vanillaModern,
    fabric: { mainClass: 'net.fabricmc.loader.impl.launch.knot.KnotClient', extraLibraries: [R('libraries/net/fabricmc/fabric-loader/0.15.0/fabric-loader-0.15.0.jar')] } },
  { name: 'versión moderna sin -cp en el JSON (se agrega)', instance: baseInstance, account: offline, settings: baseSettings,
    details: { mainClass: 'M', arguments: { jvm: ['-Dx=1'], game: ['--username', '${auth_player_name}', '${clave_desconocida}'] } } },
];

const out = [];
for (const c of cases) {
  currentSettings = c.settings;
  const inst = install(c.details);
  if (c.loaderProfile) { inst.loaderProfile = c.loaderProfile; inst.loaderLibraries = c.loaderLibraries; }
  // Fabric: buildLaunchCommand lo resuelve con red; se reproduce el mismo efecto sin ella.
  const fabric = c.fabric;
  const run = async () => {
    if (fabric) {
      const lm = require('../src/core/loaderManager.js');
      lm.installFabricLike = async () => fabric;
    }
    return launcher.buildLaunchCommand(
      { ...c.instance, loaderVersion: c.instance.loaderVersion || (fabric ? '0.15.0' : null) },
      c.account, inst, '/usr/bin/java', c.directConnect || null, c.quickPlay || null,
    );
  };
  out.push(run().then((r) => ({
    name: c.name, instance: c.instance, account: c.account, settings: c.settings, details: c.details,
    install: { classpath: inst.classpath, nativesDir: inst.nativesDir, assetsDir: inst.assetsDir, assetIndexId: inst.assetIndexId, gameRoot: inst.gameRoot },
    loaderProfile: c.loaderProfile || null, loaderLibraries: c.loaderLibraries || [], fabric: c.fabric || null,
    directConnect: c.directConnect || null, quickPlay: c.quickPlay || null,
    expected: { args: r.args, fullscreen: r.fullscreen, usedQuickPlaySingleplayer: r.usedQuickPlaySingleplayer, cwd: r.cwd },
  })));
}
Promise.all(out).then((res) => {
  const dest = path.join(__dirname, '..', 'src-tauri', 'tests', 'golden', 'launch_cases.json');
  fs.writeFileSync(dest, JSON.stringify({ generatedBy: 'scripts/golden-launch.cjs', platform: process.platform, cases: res }, null, 2));
  console.log(`${res.length} casos → ${dest}`);
  fs.rmSync(tmp, { recursive: true, force: true });
});
