import { useEffect, useRef, useState } from 'react';
import { Globe } from 'lucide-react';
import { t, SUPPORTED_LOCALES } from '@/lib/i18n';
import { useLocaleContext } from '@/App';
import { railButtonClassName } from './sidebarRail';

/**
 * Language picker: an icon button for the rail / drawer. The list opens to the
 * right of the button (`side`, desktop rail) or above it (`up`, mobile drawer).
 */
export function LanguageMenu({ placement }: { placement: 'side' | 'up' }) {
  const { locale, setAppLocale } = useLocaleContext();
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const handler = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener('mousedown', handler);
    return () => document.removeEventListener('mousedown', handler);
  }, []);

  const label = t('settings.language');

  return (
    <div ref={ref} className="relative" style={{ zIndex: 9999 }}>
      <button
        type="button"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        aria-label={label}
        title={`${label}: ${locale.toUpperCase()}`}
        className={railButtonClassName}
      >
        <Globe className="h-[22px] w-[22px] shrink-0" />
      </button>

      {open && (
        <div
          className={[
            'absolute rounded-xl border overflow-hidden shadow-lg',
            placement === 'side' ? 'left-full bottom-0 ml-2' : 'left-0 bottom-full mb-2',
          ].join(' ')}
          style={{
            background: 'var(--pc-bg-elevated)',
            borderColor: 'var(--pc-border)',
            maxHeight: '360px',
            overflowY: 'auto',
            minWidth: '200px',
            zIndex: 9999,
          }}
        >
          {SUPPORTED_LOCALES.map(({ code, name }) => (
            <button
              key={code}
              type="button"
              onClick={() => {
                setAppLocale(code);
                setOpen(false);
              }}
              className="w-full px-3 py-2 text-xs text-left flex items-center gap-2.5 transition-colors"
              style={{
                color: code === locale ? 'var(--pc-accent)' : 'var(--pc-text-secondary)',
                background: code === locale ? 'var(--pc-accent-glow)' : 'transparent',
                fontWeight: code === locale ? 600 : 400,
              }}
              onMouseEnter={(e) => {
                if (code !== locale) {
                  e.currentTarget.style.background = 'var(--pc-hover)';
                  e.currentTarget.style.color = 'var(--pc-text-primary)';
                }
              }}
              onMouseLeave={(e) => {
                if (code !== locale) {
                  e.currentTarget.style.background = 'transparent';
                  e.currentTarget.style.color = 'var(--pc-text-secondary)';
                }
              }}
            >
              <span className="flex-1">{name}</span>
              <span className="font-mono opacity-40">{code.toUpperCase()}</span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
