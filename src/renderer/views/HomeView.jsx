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
  const recent = sorted.slice(0, 1);
  const hotbar = sorted.slice(0, 9);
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

  // Como en el juego: las teclas 1-9 abren la instancia del casillero.
  useEffect(() => {
    function onKey(e) {
      if (e.ctrlKey || e.metaKey || e.altKey || e.repeat) return;
      const tag = (e.target?.tagName || '').toLowerCase();
      if (tag === 'input' || tag === 'textarea' || tag === 'select' || e.target?.isContentEditable) return;
      if (showCreate) return;
      const n = Number(e.key);
      const inst = Number.isInteger(n) && n >= 1 ? hotbar[n - 1] : null;
      if (inst) navigate(`/instances/${inst.id}`);
    }
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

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

  const last = recent[0] || null;
  const favoriteMs = favoriteInstance?.totalPlaytime || 0;

  return (
    <div className="home-layout hl-home">
      <motion.section
        className="hl-stage"
        initial={{ opacity: 0 }}
        animate={{ opacity: 1 }}
        transition={{ duration: 0.35 }}
      >
        <div className="hl-stage-main">
          <div className="hl-stage-greeting">
            <h1 className="hl-title">
              {activeAccount ? t('home.welcomeNamed', { name: activeAccount.username }) : t('home.welcome')}
            </h1>
            <p className="hl-sub">
              {activeAccount
                ? t('home.connected', {
                    name: activeAccount.username,
                    type: activeAccount.type === 'premium' ? t('account.premium') : t('account.offline'),
                  })
                : t('home.noAccount')}
            </p>
          </div>
        {last ? (
          <div className="hl-resume">
            <Link to={`/instances/${last.id}`} className="hl-resume-icon">
              <InstanceIcon name={last.name} loader={last.loader} icon={last.icon} size={76} />
            </Link>
            <Link to={`/instances/${last.id}`} className="hl-resume-text">
              <span className="hl-resume-kicker">{t('home.continue')}</span>
              <span className="hl-resume-name">{last.name}</span>
              <span className="hl-resume-meta">
                {last.mcVersion} {last.loader}
                {last.lastPlayed ? ` – ${new Date(last.lastPlayed).toLocaleDateString(t.dateLocale)}` : ` – ${t('home.neverPlayed')}`}
              </span>
            </Link>
            <motion.button
              type="button"
              className="btn-primary btn-icon-label hl-resume-play"
              onClick={() => handlePlay(last.id)}
              whileHover={{ scale: 1.03 }}
              whileTap={{ scale: 0.97 }}
            >
              <Icon name="play" size={18} />
              {t('common.play')}
            </motion.button>
          </div>
        ) : (
          <div className="hl-resume hl-resume-empty">
            <div className="hl-resume-text">
              <span className="hl-resume-name">{t('home.emptyInstances')}</span>
              <span className="hl-resume-meta">{t('home.emptyHint')}</span>
            </div>
            <motion.button
              type="button"
              className="btn-primary btn-icon-label hl-resume-play"
              onClick={() => setShowCreate(true)}
              whileHover={{ scale: 1.03 }}
              whileTap={{ scale: 0.97 }}
            >
              <Icon name="plus" size={16} />
              {t('home.createInstance')}
            </motion.button>
          </div>
        )}

        <dl className="hl-figures">
          <div className="hl-figure">
            <dd>{formatPlaytimeShort(totalPlaytimeMs, t.lang)}</dd>
            <dt>{t('home.playtime')}</dt>
          </div>
          <div className="hl-figure">
            <dd>{instances.length}</dd>
            <dt>{t('home.stats.instances')}</dt>
          </div>
          <div className="hl-figure hl-figure-wide">
            <dd title={favoriteMs > 0 ? favoriteInstance.name : undefined}>
              {favoriteMs > 0 ? favoriteInstance.name : '—'}
            </dd>
            <dt>{t('home.favorite')}</dt>
          </div>
        </dl>
        </div>
          <div className="hl-stage-side">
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
        <div className="section-heading hl-bar-heading">
          <Icon name="layers" size={16} />
          <h3>{t('home.yourInstances')}</h3>
        </div>
        <div className="hl-bar-actions">
          <button type="button" className="home-quick-action" onClick={handleOpenInstancesFolder} disabled={!storage}>
            <Icon name="folder" size={15} />
            {t('home.openInstancesFolder')}
          </button>
          <button type="button" className="home-quick-action" onClick={handleCheckUpdates}>
            <Icon name="refresh" size={15} />
            {t('home.checkUpdates')}
          </button>
        </div>
      </div>

      <div className="hl-hotbar" role="list">
        {hotbar.map((inst, i) => (
          <Link
            key={inst.id}
            to={`/instances/${inst.id}`}
            role="listitem"
            className={`hl-slot${i === 0 ? ' is-selected' : ''}`}
            data-name={inst.name}
            aria-label={inst.name}
          >
            <InstanceIcon name={inst.name} loader={inst.loader} icon={inst.icon} size={44} radius={4} />
            <span className="hl-slot-key">{i + 1}</span>
          </Link>
        ))}
        {hotbar.length < 9 && (
          <button
            type="button"
            className="hl-slot hl-slot-new"
            data-name={t('home.createInstance')}
            aria-label={t('home.createInstance')}
            onClick={() => setShowCreate(true)}
          >
            <Icon name="plus" size={20} />
          </button>
        )}
        <Link to="/explore" className="hl-explore">
          <Icon name="compass" size={15} />
          {t('home.exploreMods')}
        </Link>
      </div>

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
