import { useEffect, useRef, useState } from 'react';
import { LogOut, UserRound } from 'lucide-react';
import { Button } from '@/components/ui';
import { providerAlias, type OidcSession } from '@/lib/auth';
import { t } from '@/lib/i18n';
import { railButtonClassName } from '@/components/layout/sidebarRail';

/**
 * Menu for a signed-in account: who is signed in, with which provider,
 * and sign-out. Sign-out ends the ZeroClaw session only; the provider's own
 * session is untouched, and the menu says so.
 */
export function AccountMenu({
  session,
  onSignOut,
  placement,
}: {
  session: OidcSession;
  onSignOut: () => Promise<void>;
  /** Where the menu opens: right of the button (desktop rail) or above it (mobile drawer). */
  placement: 'side' | 'up';
}) {
  const [open, setOpen] = useState(false);
  const [signingOut, setSigningOut] = useState(false);
  const [error, setError] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const provider = providerAlias(session.provider);
  const name = session.display_name || session.principal_id;

  useEffect(() => {
    if (!open) return;
    const handler = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', handler);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', handler);
      document.removeEventListener('keydown', onKey);
    };
  }, [open]);

  const signOut = async () => {
    setSigningOut(true);
    setError(false);
    try {
      await onSignOut();
    } catch {
      setError(true);
      setSigningOut(false);
    }
  };

  return (
    <div ref={ref} className="relative" style={{ zIndex: 9999 }}>
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
        aria-haspopup="true"
        aria-label={t('auth.account.menu')}
        title={name}
        className={railButtonClassName}
      >
        <UserRound className="h-[22px] w-[22px] shrink-0" />
      </button>

      {open && (
        <div
          className={[
            'absolute w-72 rounded-xl border shadow-lg p-3 text-xs',
            placement === 'side' ? 'left-full bottom-0 ml-2' : 'left-0 bottom-full mb-2',
          ].join(' ')}
          style={{
            background: 'var(--pc-bg-elevated)',
            borderColor: 'var(--pc-border)',
            color: 'var(--pc-text-secondary)',
          }}
        >
          <div className="mb-3">
            <div className="text-sm font-semibold truncate" style={{ color: 'var(--pc-text-primary)' }}>
              {name}
            </div>
            <div className="mt-0.5" style={{ color: 'var(--pc-text-muted)' }}>
              {t('auth.account.signed_in_with').replace('{provider}', provider)}
              {session.admin && <> · {t('auth.account.admin')}</>}
            </div>
          </div>
          <Button
            variant="ghost"
            onClick={() => void signOut()}
            disabled={signingOut}
            className="w-full justify-start h-9 px-3 gap-1.5 hover:text-status-error hover:border-status-error/25 hover:bg-status-error/10"
          >
            <LogOut className="h-[18px] w-[18px] shrink-0" />
            {t('auth.sign_out')}
          </Button>
          <p className="mt-2 leading-relaxed" style={{ color: 'var(--pc-text-muted)' }}>
            {t('auth.account.sign_out_note').replace('{provider}', provider)}
          </p>
          {error && (
            <p role="alert" className="mt-2 leading-relaxed" style={{ color: 'var(--color-status-error)' }}>
              {t('auth.sign_out_failed')}
            </p>
          )}
        </div>
      )}
    </div>
  );
}
