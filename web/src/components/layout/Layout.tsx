import { useState, useEffect, useRef } from 'react';
import { Navigate, Outlet, useLocation } from 'react-router-dom';
import Sidebar from '@/components/layout/Sidebar';
import { Menu } from 'lucide-react';
import ReloadBanner from '@/components/layout/ReloadBanner';
import UnsavedChangesBanner from '@/components/layout/UnsavedChangesBanner';
import { MainColumn } from '@/components/layout/MainColumn';
import CommandPalette, { useCommandPalette } from '@/components/CommandPalette';
import { NotAvailable } from '@/components/auth/NotAvailable';
import { ErrorBoundary } from '@/App';
import { useAuth } from '@/hooks/useAuth';
import { t } from '@/lib/i18n';
import { fitToVisualViewport } from '@/lib/visualViewportFit';
import { homePathFor, navAccessFor, pathAccess } from '@/lib/navAccess';

// First-path-segment → i18n title key, so the browser tab/history/bookmark
// reflects the current page instead of a constant "ZeroClaw".
const TITLE_KEYS: Record<string, string> = {
  agents: 'nav.agents',
  config: 'nav.config',
  setup: 'nav.config',
  tools: 'nav.tools',
  skills: 'nav.skills',
  integrations: 'nav.integrations',
  cron: 'nav.cron',
  logs: 'nav.logs',
  doctor: 'nav.doctor',
  pairing: 'nav.pairing',
  canvas: 'nav.canvas',
  'acp-console': 'nav.acp',
  quickstart: 'nav.quickstart',
  memory: 'nav.memory',
};

export default function Layout() {
  const { pathname } = useLocation();
  const { open: paletteOpen, openPalette, closePalette } = useCommandPalette();
  const [sidebarOpen, setSidebarOpen] = useState(false);
  // A signed-in account without the operator dashboard lands on chat or
  // config, and a deep link to another page says it isn't available. An
  // account with neither sees that at `/` too.
  const { session, viaRelay } = useAuth();
  const access = navAccessFor(session);
  const routeAccess = pathAccess(pathname, access);
  const home = homePathFor(access);

  // Close the mobile drawer on route change.
  useEffect(() => {
    setSidebarOpen(false);
  }, [pathname]);

  // Per-route browser tab title.
  useEffect(() => {
    const seg = pathname.split('/').filter(Boolean);
    const first = seg[0];
    let name: string | null;
    if (!first) {
      name = t('nav.dashboard');
    } else if (first === 'agent' && seg[1]) {
      name = `${decodeURIComponent(seg[1])} · ${t('nav.group.chat')}`;
    } else {
      const key = TITLE_KEYS[first];
      name = key ? t(key) : null;
    }
    document.title = name ? `${name} — ZeroLite` : 'ZeroLite';
  }, [pathname]);

  // Keep the shell above the on-screen keyboard (see fitToVisualViewport).
  const shellRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = shellRef.current;
    if (!el) return;
    return fitToVisualViewport(el);
  }, []);

  return (
    // flow-root: the shell's keyboard offset is a margin-top
    // (fitToVisualViewport); without a formatting context of its own that
    // margin collapses through this box and lengthens the document instead
    // of moving the shell.
    <div className="pc-shell min-h-dvh flow-root bg-pc-base text-pc-text">
      {/* Fixed slim icon rail (desktop) + drawer (mobile). */}
      <Sidebar
        open={sidebarOpen}
        onClose={() => setSidebarOpen(false)}
        onOpenPalette={openPalette}
      />

      {/* Phones have no top bar: a slim tab on the left edge opens the drawer,
          which holds search, settings, language and the account. */}
      {!sidebarOpen && (
        <button
          type="button"
          onClick={() => setSidebarOpen(true)}
          aria-label={t('header.open_menu')}
          className="md:hidden fixed left-0 top-1/2 z-30 flex h-12 w-5 -translate-y-1/2 items-center justify-center rounded-r-lg border border-l-0 border-pc-border bg-pc-elevated text-pc-text-muted opacity-70 active:opacity-100"
        >
          <Menu className="h-3.5 w-3.5" />
        </button>
      )}

      {/* Main area — offset by the fixed 56px rail on desktop, full-width on
          mobile. The rail is always slim, so the offset is constant. `dvh`,
          not `vh`: on phones `100vh` is the toolbar-retracted height, which
          made the shell taller than the visible area and the whole page
          scrollable. */}
      <MainColumn viaRelay={viaRelay} shellRef={shellRef}>
        <ReloadBanner />
        <UnsavedChangesBanner />

        {/* Page content — ErrorBoundary keyed by the first path segment
            so the boundary resets when the user navigates between pages
            (e.g. /agent → /config), but stays mounted across param-only
            changes within a page (e.g. /config/providers → /config/browser).
            Keying on the full pathname remounted the entire route tree
            on every section click and reset scroll/state. */}
        {/* overflow-x-hidden: overflow-y-auto alone often computes overflow-x
            to auto, which lets a wide child (e.g. chat header) scroll the
            main pane sideways on phones. Body already clips the page; this
            seals the scrollport. */}
        <main className="flex-1 overflow-y-auto overflow-x-hidden min-h-0">
          <ErrorBoundary key={pathname.split('/')[1] ?? ''}>
            {pathname === '/' && !access.operatorPages && home ? (
              <Navigate to={home} replace />
            ) : routeAccess === 'allowed' ? (
              <Outlet />
            ) : (
              <NotAvailable access={routeAccess} />
            )}
          </ErrorBoundary>
        </main>
      </MainColumn>

      {/* Command palette — mounted once for the whole app. Toggled globally
          via ⌘K / Ctrl+K and from the rail search button. */}
      <CommandPalette open={paletteOpen} onClose={closePalette} />
    </div>
  );
}
