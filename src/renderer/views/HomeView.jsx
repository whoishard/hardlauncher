import React, { useEffect, useRef, useState } from 'react';
import { Link, useNavigate } from 'react-router-dom';
import { motion, AnimatePresence } from 'framer-motion';
import { useAppStore } from '../store.js';
import { useT, formatPlaytimeShort } from '../i18n.js';
import MinecraftServerList, { SignalBars } from '../components/MinecraftServerList.jsx';
import InstanceIcon from '../components/InstanceIcon.jsx';
import Icon from '../components/Icon.jsx';
import CreateInstanceModal from '../components/CreateInstanceModal.jsx';
import InstanceOptionsMenu from '../components/InstanceOptionsMenu.jsx';
import skinPreview from '../assets/skin-preview.png';
import logoMarkRed from '../assets/logo-mark.png';
import logoMarkPurple from '../assets/logo-mark-purple.png';

// Entrada escalonada tipo Solaris: el contenedor le pasa un pequeño delay
// creciente a cada hijo (staggerChildren) en vez de que todo aparezca de
// golpe. Se reutiliza para la lista de "continuar donde quedaste" y para
// la grilla de modpacks destacados.
const staggerContainer = {
  hidden: {},
  show: { transition: { staggerChildren: 0.05 } },
};
const staggerItem = {
  hidden: { opacity: 0, y: 12 },
  show: { opacity: 1, y: 0, transition: { duration: 0.25, ease: [0.16, 1, 0.3, 1] } },
};

export default function HomeView() {
  const { instances, activeAccount, refreshInstances, pushToast } = useAppStore();
  const t = useT();
  const navigate = useNavigate();
  const [showCreate, setShowCreate] = useState(false);
  // Easter egg: 5 clicks SEGUIDOS (ver skinClickTimer más abajo, se resetea
  // el contador si pasa demasiado tiempo entre uno y el siguiente) sobre el
  // sprite de la skin cambian el mensajito de "chat" de al lado para
  // siempre por uno bien distinto, en vez del texto fijo de siempre. A
  // propósito el cursor NO cambia a "pointer" sobre la imagen (ver el
  // <img> más abajo): que sea clickeable es algo para descubrir de casualidad,
  // no una interacción visible como cualquier otro botón de la pantalla.
  const [skinClickCount, setSkinClickCount] = useState(0);
  const [skinEasterEgg, setSkinEasterEgg] = useState(false);
  const skinClickTimer = useRef(null);

  function handleSkinWidgetClick() {
    if (skinEasterEgg) return; // ya está activado, no hace falta seguir contando
    clearTimeout(skinClickTimer.current);
    setSkinClickCount((prev) => {
      const next = prev + 1;
      if (next >= 5) {
        setSkinEasterEgg(true);
        return 0;
      }
      return next;
    });
    // Si pasa más de un segundo sin el siguiente click, se corta la racha
    // y hay que arrancar de nuevo desde 1 — así "5 veces seguidas" significa
    // realmente seguidas, y no 5 clicks sueltos repartidos en cualquier
    // momento de la sesión.
    skinClickTimer.current = setTimeout(() => setSkinClickCount(0), 1000);
  }
  // Solo se usa para el path de la carpeta de instancias (acceso rápido
  // "Abrir carpeta" más abajo) — ya no se muestra ningún total en bytes.
  const [storage, setStorage] = useState(null);
  // null mientras no se sabe nada todavía (o si el launcher no tiene
  // configurado el contador, ver onlinePresenceConfig.js) — en ese caso el
  // badge directamente no se muestra, en vez de mostrar "0" y sugerir que
  // no hay nadie jugando.
  const [onlinePlayers, setOnlinePlayers] = useState(null);
  // "Tu ping" del badge de abajo (ver src/core/onlinePresence.js): la
  // latencia de este launcher contra el mismo servicio que alimenta el
  // contador de arriba — no el ping a ningún server de Minecraft. Mismo
  // null-mientras-no-se-sabe que onlinePlayers, para poder mostrar el
  // spinner de carga de SignalBars (ver MinecraftServerList.jsx) en vez de
  // barras vacías apenas monta el componente.
  const [onlinePing, setOnlinePing] = useState(null);
  // Mismo isotipo (sin fondo) y mismo criterio de acento que TitleBar.jsx:
  // el "server" del badge de en línea es el launcher mismo, así que tiene
  // sentido que combine con el color elegido en Ajustes > Apariencia en
  // vez de quedar siempre rojo.
  const accentColor = useAppStore((s) => s.settings?.accentColor);
  const logoMark = accentColor === 'purple' ? logoMarkPurple : logoMarkRed;

  useEffect(() => {
    let cancelled = false;
    window.hardLauncher.storage.info().then((info) => {
      if (!cancelled) setStorage(info);
    });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    window.hardLauncher.onlinePlayers.get().then((count) => {
      if (!cancelled) setOnlinePlayers(count);
    });
    const unsubscribe = window.hardLauncher.onlinePlayers.onUpdate((count) => setOnlinePlayers(count));
    return () => {
      cancelled = true;
      unsubscribe();
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    window.hardLauncher.onlinePlayers.getPing().then((ms) => {
      if (!cancelled) setOnlinePing(ms);
    });
    const unsubscribe = window.hardLauncher.onlinePlayers.onPingUpdate((ms) => setOnlinePing(ms));
    return () => {
      cancelled = true;
      unsubscribe();
    };
  }, []);

  // "Continuar donde quedaste": las 3 últimas jugadas, la más reciente primero.
  const sorted = [...instances].sort((a, b) => (b.lastPlayed || 0) - (a.lastPlayed || 0));
  const totalPlaytimeMs = instances.reduce((sum, inst) => sum + (inst.totalPlaytime || 0), 0);
  // Instancia con más horas jugadas: se muestra como dato extra dentro de la
  // tarjeta de tiempo jugado (ver home-hero-summary-card más abajo) para
  // aprovechar el espacio que antes quedaba vacío al lado del saludo. Solo
  // cuenta si tiene algo de tiempo jugado; si todas están en 0 no hay
  // "favorita" real que mostrar.
  const favoriteInstance = instances.reduce(
    (best, inst) => ((inst.totalPlaytime || 0) > (best?.totalPlaytime || 0) ? inst : best),
    null
  );

  function handlePlay(instanceId) {
    navigate(`/instances/${instanceId}?autoplay=1`);
  }

  function handleOpenInstancesFolder() {
    if (storage) window.hardLauncher.storage.openFolder(storage.instances.path);
  }

  function handleCheckUpdates() {
    // El resultado (ya tenés la última / descargando / error) lo muestra
    // solo <UpdateToast/>, montado siempre en App.jsx — no hace falta
    // esperar la respuesta ni manejar nada acá.
    window.hardLauncher.updater.check();
  }

  const last = sorted[0] || null;
  const others = sorted.slice(1, 8);
  const favoriteMs = favoriteInstance?.totalPlaytime || 0;
  const lastDate = last?.lastPlayed
    ? new Date(last.lastPlayed).toLocaleDateString(t.dateLocale, { day: 'numeric', month: 'short' })
    : t('home.neverPlayed');

  return (
    <div className="home-layout hl-home">
      <motion.section
        className="hl-hero"
        initial={{ opacity: 0, y: 8 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.35, ease: [0.16, 1, 0.3, 1] }}
      >
        {last && (
          <span className="hl-ghost" aria-hidden="true">
            {last.mcVersion}
          </span>
        )}

        <div className="hl-hero-main">
          <p className="hl-hello">
            {activeAccount ? t('home.welcomeNamed', { name: activeAccount.username }) : t('home.welcome')}
          </p>

          {last ? (
            <>
              <div className="hl-hero-title-row">
                <Link to={`/instances/${last.id}`} className="hl-hero-icon">
                  <InstanceIcon name={last.name} loader={last.loader} icon={last.icon} size={64} />
                </Link>
                <Link to={`/instances/${last.id}`} className="hl-hero-name" title={last.name}>
                  {last.name}
                </Link>
              </div>
              <div className="hl-chips">
                <span className="hl-chip">{last.mcVersion}</span>
                <span className="hl-chip">{last.loader}</span>
                <span className="hl-chip">{lastDate}</span>
                {(last.totalPlaytime || 0) > 0 && (
                  <span className="hl-chip">{formatPlaytimeShort(last.totalPlaytime, t.lang)}</span>
                )}
              </div>
              <div className="hl-hero-actions">
                <motion.button
                  type="button"
                  className="btn-primary btn-icon-label hl-play"
                  onClick={() => handlePlay(last.id)}
                  whileHover={{ scale: 1.03 }}
                  whileTap={{ scale: 0.97 }}
                >
                  <Icon name="play" size={20} />
                  {t('common.play')}
                </motion.button>
                <Link to={`/instances/${last.id}`} className="btn-secondary hl-open">
                  {t('home.openInstance')}
                </Link>
              </div>
            </>
          ) : (
            <>
              <h1 className="hl-hero-name hl-hero-name-empty">{t('home.emptyInstances')}</h1>
              <p className="hl-hero-hint">{activeAccount ? t('home.emptyHint') : t('home.noAccount')}</p>
              <div className="hl-hero-actions">
                <motion.button
                  type="button"
                  className="btn-primary btn-icon-label hl-play"
                  onClick={() => setShowCreate(true)}
                  whileHover={{ scale: 1.03 }}
                  whileTap={{ scale: 0.97 }}
                >
                  <Icon name="plus" size={18} />
                  {t('home.createInstance')}
                </motion.button>
                <Link to="/explore" className="btn-secondary hl-open">
                  {t('home.exploreMods')}
                </Link>
              </div>
            </>
          )}
        </div>

        <div className="hl-hero-side">
          <div className="mc-server-row home-hero-online-server">
            <div className="mc-server-icon home-hero-online-server-icon">
              <img src={logoMark} alt="" />
            </div>
            <div className="mc-server-info">
              <div className="mc-server-name">{t('home.stats.online')}</div>
            </div>
            <div className="mc-server-meta">
              <span className="mc-server-players">
                {onlinePlayers === null ? '—' : onlinePlayers}
                <Icon name="user" size={13} />
              </span>
              <SignalBars
                ping={onlinePing}
                loading={onlinePlayers === null && onlinePing === null}
                showTitle={false}
              />
            </div>
          </div>
          <div className="home-hero-skin-widget">
            <img
              className="home-hero-skin-widget-img"
              src={skinPreview}
              alt="Skin de Minecraft"
              onClick={handleSkinWidgetClick}
            />
            <span className="home-hero-skin-chat">
              {skinEasterEgg ? (
                <>
                  <span className="home-hero-skin-chat-name">NoSoyHard</span>: I love you Milagros{' '}
                  <Icon
                    name="heart"
                    size={11}
                    style={{ display: 'inline', verticalAlign: -1, color: '#ff6b81', fill: 'currentColor' }}
                  />
                </>
              ) : (
                <>
                  <span className="home-hero-skin-chat-name">NoSoyHard</span>: Blox Fruits trash.
                </>
              )}
            </span>
          </div>
        </div>
      </motion.section>

      <div className="hl-bar">
        <h3 className="hl-bar-title">{t('home.yourInstances')}</h3>
        <div className="hl-bar-actions">
          <button
            type="button"
            className="hl-icon-btn"
            title={t('home.openInstancesFolder')}
            aria-label={t('home.openInstancesFolder')}
            onClick={handleOpenInstancesFolder}
            disabled={!storage}
          >
            <Icon name="folder" size={16} />
          </button>
          <button
            type="button"
            className="hl-icon-btn"
            title={t('home.checkUpdates')}
            aria-label={t('home.checkUpdates')}
            onClick={handleCheckUpdates}
          >
            <Icon name="refresh" size={16} />
          </button>
        </div>
      </div>

      <motion.div
        className="hl-grid"
        variants={staggerContainer}
        initial="hidden"
        animate="show"
      >
        {others.map((inst) => (
          <motion.div key={inst.id} variants={staggerItem}>
            <Link to={`/instances/${inst.id}`} className="hl-tile" title={inst.name}>
              <InstanceIcon name={inst.name} loader={inst.loader} icon={inst.icon} size={40} />
              <span className="hl-tile-text">
                <span className="hl-tile-name">{inst.name}</span>
                <span className="hl-tile-meta">
                  {inst.mcVersion} · {inst.loader}
                </span>
              </span>
            </Link>
          </motion.div>
        ))}
        <motion.div variants={staggerItem}>
          <button type="button" className="hl-tile hl-tile-new" onClick={() => setShowCreate(true)}>
            <span className="hl-tile-plus">
              <Icon name="plus" size={18} />
            </span>
            <span className="hl-tile-name">{t('home.createInstance')}</span>
          </button>
        </motion.div>
      </motion.div>

      <div className="section-heading">
        <Icon name="globe" size={16} />
        <h3>{t('servers.title')}</h3>
      </div>
      <MinecraftServerList />

      <AnimatePresence>
        {showCreate && (
          <CreateInstanceModal
            onClose={() => setShowCreate(false)}
            onCreated={(newId) => {
              setShowCreate(false);
              refreshInstances();
              if (newId) navigate(`/instances/${newId}`);
            }}
          />
        )}
      </AnimatePresence>
    </div>
  );
}
