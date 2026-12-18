import React from 'react';

// Los logos de Fabric, Forge, NeoForge y Quilt son los oficiales de cada
// proyecto (ver assets/loaders/CREDITOS.md). Vanilla usa el bloque de
// pasto de Minecraft, armado con las texturas originales del juego. `bg` es el fondo neutro de la
// insignia para que los logos a todo color se vean bien.
import fabricLogo from '../assets/loaders/fabric.png';
import forgeLogo from '../assets/loaders/forge.png';
import neoforgeLogo from '../assets/loaders/neoforge.png';
import quiltLogo from '../assets/loaders/quilt.svg';
import vanillaLogo from '../assets/loaders/vanilla.png';

const NEUTRAL_BG = '#1b1c21';
export const LOADER_BADGES = {
  vanilla: { glyph: 'grassBlock', color: '#79c05a', bg: NEUTRAL_BG },
  fabric: { glyph: 'fabric', color: '#dbd0b4', bg: NEUTRAL_BG },
  forge: { glyph: 'forge', color: '#dfa86a', bg: NEUTRAL_BG },
  neoforge: { glyph: 'neoforge', color: '#e08a3c', bg: NEUTRAL_BG },
  quilt: { glyph: 'quilt', color: '#9722ff', bg: NEUTRAL_BG },
};

const LOGO_SRC = { grassBlock: vanillaLogo, fabric: fabricLogo, forge: forgeLogo, neoforge: neoforgeLogo, quilt: quiltLogo };

// Insignia del loader: logo oficial en una imagen, centrado y sin deformar.
export function LoaderGlyph({ glyph, size, color = '#fff' }) {
  switch (glyph) {
    default: {
      const src = LOGO_SRC[glyph];
      if (!src) return null;
      const inner = Math.round(size * 0.86);
      return (
        <img
          src={src}
          width={inner}
          height={inner}
          alt=""
          draggable={false}
          style={{ objectFit: 'contain', imageRendering: glyph !== 'quilt' && glyph !== 'forge' ? 'pixelated' : 'auto', display: 'block' }}
        />
      );
    }
  }
}

// Ícono por defecto propio de Hard Launcher: un bloque isométrico con las
// tres caras en tonos del color de acento (por eso cambia solo con el tema),
// una grieta de luz en la arista central y dos chispas de píxel. No imita a
// ningún bloque ni logo existente.
function DefaultMark({ size }) {
  const top = 'color-mix(in srgb, var(--accent-primary) 55%, #fff)';
  const left = 'var(--accent-primary)';
  const right = 'color-mix(in srgb, var(--accent-primary) 55%, #000)';
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" aria-hidden="true">
      <polygon points="8,1.5 14.2,4.9 8,8.3 1.8,4.9" style={{ fill: top }} />
      <polygon points="1.8,4.9 8,8.3 8,14.8 1.8,11.4" style={{ fill: left }} />
      <polygon points="14.2,4.9 8,8.3 8,14.8 14.2,11.4" style={{ fill: right }} />
      <path d="M8 8.3V14.8" stroke="#fff" strokeOpacity="0.55" strokeWidth="0.5" />
      <path d="M1.8 4.9 8 8.3l6.2-3.4" fill="none" stroke="#fff" strokeOpacity="0.35" strokeWidth="0.4" />
      <rect x="3.3" y="6.6" width="1.3" height="1.3" fill="#fff" fillOpacity="0.55" transform="skewY(30)" />
      <rect x="12.2" y="0.9" width="1" height="1" fill="#fff" fillOpacity="0.8" />
      <rect x="13.6" y="2.3" width="0.6" height="0.6" fill="#fff" fillOpacity="0.5" />
    </svg>
  );
}

/**
 * Ícono de la instancia: la imagen personalizada si el usuario subió una, o
 * si no, siempre el mismo cuadradito verde con el glifo de caja/cubo en
 * blanco — el mismo placeholder "sin ícono" que usa Modrinth para
 * proyectos que no subieron uno propio, en vez de un color generado por
 * instancia (antes cada instancia tenía su propio degradé según el hash de
 * su nombre; ahora todas comparten el mismo default reconocible, y lo que
 * distingue a cada una es su ícono personalizado cuando lo tiene). Insignia
 * con el mod loader en la esquina cuando no es Vanilla, en ambos casos.
 */
export default function InstanceIcon({ name, loader, icon, size = 44, radius }) {
  const badge = LOADER_BADGES[loader];
  const r = radius ?? Math.max(6, Math.round(size * 0.24));

  const badgeSize = Math.max(14, Math.round(size * 0.42));

  if (icon) {
    return (
      <div
        className="instance-icon instance-icon-custom"
        style={{ width: size, height: size, borderRadius: r, backgroundImage: `url(${icon})` }}
      >
        {badge && (
          <span
            className="instance-icon-badge"
            style={{ background: badge.bg || badge.color, width: badgeSize, height: badgeSize }}
            title={loader}
          >
            <LoaderGlyph glyph={badge.glyph} size={badgeSize * 0.8} />
          </span>
        )}
      </div>
    );
  }

  return (
    <div
      className="instance-icon instance-icon-default"
      style={{ width: size, height: size, borderRadius: r }}
    >
      <DefaultMark size={size * 0.78} />
      {badge && (
        <span
          className="instance-icon-badge"
          style={{ background: badge.bg || badge.color, width: badgeSize, height: badgeSize }}
          title={loader}
        >
          <LoaderGlyph glyph={badge.glyph} size={badgeSize * 0.8} />
        </span>
      )}
    </div>
  );
}

