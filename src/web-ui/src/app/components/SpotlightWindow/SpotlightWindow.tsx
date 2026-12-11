import { useCallback, useEffect } from 'react';
import { emit } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { api } from '@/infrastructure/api/service-api/ApiClient';
import { WorkspaceProvider } from '@/infrastructure/contexts/WorkspaceProvider';
import { GlobalSearchContent } from '@/app/global-search/GlobalSearchRoot';
import type { GlobalSearchTarget } from '@/app/global-search/types';
import { createLogger } from '@/shared/utils/logger';
import './SpotlightWindow.scss';

const log = createLogger('SpotlightWindow');

/**
 * The r7 host spotlight window: a frameless floating sheet that renders the
 * shared global-search content. The window owns no product stores (opening a
 * session or file here would act on an invisible duplicate UI), so a result is
 * forwarded to the main window, which performs the real activation through its
 * own `activateGlobalSearchTarget` listener.
 */
function SpotlightSurface() {
  const close = useCallback(() => {
    void getCurrentWindow().close().catch(error => {
      log.debug('Spotlight window close failed', { error });
    });
  }, []);

  const activate = useCallback(async (target: GlobalSearchTarget) => {
    try {
      await emit('spotlight://activate', { target });
    } catch (error) {
      log.warn('Spotlight target forwarding failed', { targetKind: target.kind, error });
    }
    try {
      await api.invoke('show_main_window');
    } catch (error) {
      log.debug('Spotlight could not focus the main window', { error });
    }
    close();
  }, [close]);

  useEffect(() => {
    document.documentElement.classList.add('openbitfun-spotlight-window-root');
    document.body.classList.add('openbitfun-spotlight-window-body');
    let disposed = false;
    // Dismiss like a spotlight sheet: losing focus closes the window. The
    // first focus event can arrive before the window is actually focused, so
    // only an observed focus→blur transition closes.
    let everFocused = false;
    let unlisten: (() => void) | null = null;
    void getCurrentWindow().onFocusChanged(focused => {
      if (disposed) return;
      if (focused) {
        everFocused = true;
        return;
      }
      if (everFocused) close();
    }).then(stop => {
      if (disposed) stop();
      else unlisten = stop;
    }).catch(error => {
      log.debug('Spotlight focus listener unavailable', { error });
    });

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        close();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);

    return () => {
      disposed = true;
      unlisten?.();
      window.removeEventListener('keydown', onKeyDown, true);
      document.documentElement.classList.remove('openbitfun-spotlight-window-root');
      document.body.classList.remove('openbitfun-spotlight-window-body');
    };
  }, [close]);

  return (
    <div className="openbitfun-spotlight" data-openbitfun-component="spotlight" data-openbitfun-part="surface">
      <GlobalSearchContent
        active
        autoFocus
        variant="embedded"
        onActivateTarget={activate}
      />
    </div>
  );
}

export default function SpotlightWindow() {
  return (
    <WorkspaceProvider>
      <SpotlightSurface />
    </WorkspaceProvider>
  );
}
