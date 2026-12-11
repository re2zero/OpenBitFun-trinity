import { useEffect } from 'react';
import { api } from '@/infrastructure/api/service-api/ApiClient';
import { createLogger } from '@/shared/utils/logger';

const log = createLogger('SpotlightLauncher');

const SPOTLIGHT_STROKE = { code: 'Space', ctrl: true, alt: true };

/**
 * r7 T17: Ctrl/Cmd+Alt+Space toggles the host spotlight window.
 *
 * The gpui host webview owns keyboard focus, so the GPUI action binding never
 * sees the keystroke; the page registers it and calls the host-only toggle
 * command. The hook is inert outside the gpui web host (`window.ipc` is the
 * host marker), so the Tauri desktop keeps its in-window global search.
 */
export function useSpotlightLauncher(): void {
  useEffect(() => {
    if (typeof window === 'undefined') return;
    const hostWindow = window as unknown as { ipc?: { postMessage?: unknown } };
    if (typeof hostWindow.ipc?.postMessage !== 'function') return;

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.repeat || !SPOTLIGHT_STROKE.ctrl || !event.ctrlKey || !event.altKey) return;
      if (event.code !== SPOTLIGHT_STROKE.code) return;
      event.preventDefault();
      event.stopPropagation();
      void api.invoke('web_host_toggle_spotlight').catch(error => {
        log.debug('Spotlight toggle failed', { error });
      });
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, []);
}
