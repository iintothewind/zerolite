import { useState } from 'react';
import { LogOut, Settings } from 'lucide-react';
import { t } from '@/lib/i18n';
import { useAuth } from '@/hooks/useAuth';
import { SettingsModal } from '@/components/SettingsModal';
import { AccountMenu } from '@/components/auth/AccountMenu';
import { LanguageMenu } from './LanguageMenu';
import { railButtonClassName } from './sidebarRail';

/**
 * The utility controls (column in the desktop rail, row in the mobile drawer): settings, language, and the account
 * menu (signed in with a provider) or sign-out (paired). These used to live in
 * a top bar, which the layout no longer has.
 */
export function RailControls({ layout }: { layout: 'rail' | 'drawer' }) {
  const placement = layout === 'rail' ? 'side' : 'up';
  const { logout, session, signOut } = useAuth();
  const [settingsOpen, setSettingsOpen] = useState(false);

  const handleLogout = () => {
    if (window.confirm(t('auth.logout_confirm'))) logout();
  };

  return (
    <div className={layout === 'rail' ? 'flex flex-col gap-1 px-1.5 pb-2' : 'flex flex-row items-center gap-1 px-2 pb-2'}>
      <button
        type="button"
        onClick={() => setSettingsOpen(true)}
        title={t('settings.title')}
        aria-label={t('settings.title')}
        className={railButtonClassName}
      >
        <Settings className="h-[22px] w-[22px] shrink-0" />
      </button>

      <LanguageMenu placement={placement} />

      {session ? (
        <AccountMenu session={session} onSignOut={signOut} placement={placement} />
      ) : (
        <button
          type="button"
          onClick={handleLogout}
          title={t('auth.logout')}
          aria-label={t('auth.logout')}
          className={`${railButtonClassName} hover:!text-status-error hover:!bg-status-error/10`}
        >
          <LogOut className="h-[22px] w-[22px] shrink-0" />
        </button>
      )}

      <SettingsModal open={settingsOpen} onClose={() => setSettingsOpen(false)} />
    </div>
  );
}
