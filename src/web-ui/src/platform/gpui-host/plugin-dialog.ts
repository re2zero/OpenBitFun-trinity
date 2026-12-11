/**
 * Drop-in for `@tauri-apps/plugin-dialog` on the gpui-webview host.
 *
 * Requests keep the plugin's command names (`plugin:dialog|open`, …) so the
 * host handler table mirrors the Tauri side one-for-one.
 *
 * Open/save are real host dialogs. The host IPC is synchronous, so the reply
 * arrives as a `host:dialog-result` event correlated by a per-request token
 * (the host starts the XDG portal prompt and answers an ack immediately).
 * Message/ask/confirm render inside the page: the native webview covers every
 * GPUI pixel, so a window-level GPUI dialog would be invisible.
 */
import { i18nService } from '@/infrastructure/i18n';

import { invokeHost, listenHost, type UnlistenFn } from './runtime';

export type DialogFilter = { name: string; extensions: string[] };

export interface OpenDialogOptions {
  title?: string;
  defaultPath?: string;
  multiple?: boolean;
  directory?: boolean;
  filters?: DialogFilter[];
  recursive?: boolean;
  canCreateDirectories?: boolean;
}

export interface SaveDialogOptions {
  title?: string;
  defaultPath?: string;
  filters?: DialogFilter[];
  canCreateDirectories?: boolean;
}

export interface MessageDialogOptions {
  title?: string;
  kind?: 'info' | 'warning' | 'error';
  okLabel?: string;
}

export interface ConfirmDialogOptions {
  title?: string;
  kind?: 'info' | 'warning' | 'error';
  okLabel?: string;
  cancelLabel?: string;
}

interface DialogResultPayload {
  token?: unknown;
  result?: unknown;
  error?: unknown;
}

/** Correlation event the host pushes when a portal dialog completes. */
const DIALOG_RESULT_EVENT = 'host:dialog-result';

let dialogSequence = 0;

function requestHostDialog<T>(method: string, options: unknown): Promise<T> {
  const token = `gpui-dialog-${Date.now()}-${++dialogSequence}`;
  return new Promise<T>((resolve, reject) => {
    let settled = false;
    let unlisten: UnlistenFn | null = null;
    const finish = (complete: () => void) => {
      if (settled) return;
      settled = true;
      if (unlisten) unlisten();
      complete();
    };
    void listenHost(DIALOG_RESULT_EVENT, payload => {
      const reply = payload as DialogResultPayload | null;
      if (!reply || reply.token !== token) return;
      if (reply.error !== undefined && reply.error !== null) {
        finish(() => reject(new Error(String(reply.error))));
      } else {
        finish(() => resolve(reply.result as T));
      }
    }).then(dispose => {
      if (settled) dispose();
      else unlisten = dispose;
    });
    invokeHost(method, { token, options }).catch(error => finish(() => reject(error as Error)));
  });
}

export async function open(options: OpenDialogOptions = {}): Promise<string | string[] | null> {
  const result = await requestHostDialog<unknown>('plugin:dialog|open', options ?? {});
  if (Array.isArray(result)) {
    return result.filter((path): path is string => typeof path === 'string');
  }
  return typeof result === 'string' && result.length > 0 ? result : null;
}

export async function save(options: SaveDialogOptions = {}): Promise<string | null> {
  const result = await requestHostDialog<unknown>('plugin:dialog|save', options ?? {});
  return typeof result === 'string' && result.length > 0 ? result : null;
}

interface PageDialogButton {
  id: string;
  label: string;
  primary?: boolean;
}

interface PageDialogOptions {
  title?: string;
  message: string;
  kind?: 'info' | 'warning' | 'error';
  buttons: PageDialogButton[];
}

/**
 * Default button labels come from the shared components catalog (the dialog
 * seam renders inside the page, so it follows the page locale); the plain
 * English fallback covers a dialog shown before i18n initialization.
 */
async function dialogLabel(
  key: 'dialog.confirm.ok' | 'dialog.confirm.cancel',
  fallback: string,
): Promise<string> {
  await i18nService.loadNamespace('components').catch(() => undefined);
  try {
    const label = i18nService.getT()(key, { ns: 'components' });
    return typeof label === 'string' && label !== key ? label : fallback;
  } catch {
    return fallback;
  }
}

function pageDialogButtonTheme(
  primary: boolean,
  kind?: string,
): { background: string; color: string; border: string } {
  if (primary) {
    return {
      background:
        kind === 'error'
          ? 'var(--dtk-color-text-warning, #c0392b)'
          : 'var(--openbitfun-color-accent-default, var(--dtk-color-highlight, #2f6feb))',
      color: '#ffffff',
      border: 'transparent',
    };
  }
  return {
    background: 'var(--dtk-color-button, transparent)',
    color: 'var(--openbitfun-color-content-primary, var(--dtk-color-window-text, #1f1f1f))',
    border: 'var(--dtk-color-frame-border, rgba(0, 0, 0, 0.18))',
  };
}

/** In-page modal: resolves with the clicked button id. */
function showPageDialog(options: PageDialogOptions): Promise<string> {
  if (typeof document === 'undefined' || !document.body) {
    return Promise.resolve(options.buttons[options.buttons.length - 1]?.id ?? '');
  }
  return new Promise<string>(resolve => {
    const overlay = document.createElement('div');
    overlay.setAttribute('role', 'dialog');
    overlay.setAttribute('aria-modal', 'true');
    overlay.style.cssText = [
      'position:fixed',
      'inset:0',
      'z-index:2147483600',
      'display:flex',
      'align-items:center',
      'justify-content:center',
      'background:rgba(0, 0, 0, 0.42)',
      'font-family:var(--dtk-font-family, system-ui, sans-serif)',
      'font-size:13px',
    ].join(';');

    const card = document.createElement('div');
    card.style.cssText = [
      'min-width:320px',
      'max-width:440px',
      'padding:18px 20px 14px',
      'border-radius:var(--dtk-radius, 8px)',
      'background:var(--openbitfun-color-surface-panel, var(--dtk-color-window, #ffffff))',
      'color:var(--openbitfun-color-content-primary, var(--dtk-color-window-text, #1f1f1f))',
      'border:1px solid var(--dtk-color-frame-border, rgba(0, 0, 0, 0.18))',
      'box-shadow:0 12px 40px rgba(0, 0, 0, 0.28)',
    ].join(';');

    if (options.title) {
      const heading = document.createElement('div');
      heading.textContent = options.title;
      heading.style.cssText = 'font-weight:600;font-size:14px;margin-bottom:8px';
      card.appendChild(heading);
    }

    const body = document.createElement('div');
    body.textContent = options.message;
    body.style.cssText = [
      'white-space:pre-wrap',
      'line-height:1.5',
      'margin-bottom:16px',
      'color:var(--openbitfun-color-content-primary, var(--dtk-color-window-text, #1f1f1f))',
    ].join(';');
    card.appendChild(body);

    const row = document.createElement('div');
    row.style.cssText = 'display:flex;justify-content:flex-end;gap:8px';

    let closed = false;
    let keyHandler: ((event: KeyboardEvent) => void) | null = null;
    const buttons: HTMLButtonElement[] = [];
    const close = (id: string) => {
      if (closed) return;
      closed = true;
      if (keyHandler) window.removeEventListener('keydown', keyHandler, true);
      overlay.remove();
      resolve(id);
    };

    for (const button of options.buttons) {
      const element = document.createElement('button');
      element.type = 'button';
      element.textContent = button.label;
      const theme = pageDialogButtonTheme(Boolean(button.primary), options.kind);
      element.style.cssText = [
        'min-width:72px',
        'padding:5px 14px',
        'border-radius:6px',
        'cursor:pointer',
        'font:inherit',
        `background:${theme.background}`,
        `color:${theme.color}`,
        `border:1px solid ${theme.border}`,
      ].join(';');
      element.addEventListener('click', () => close(button.id));
      row.appendChild(element);
      buttons.push(element);
    }
    card.appendChild(row);
    overlay.appendChild(card);

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        const cancel = options.buttons.find(button => !button.primary);
        close(cancel?.id ?? options.buttons[0]?.id ?? '');
      } else if (event.key === 'Enter') {
        event.preventDefault();
        event.stopPropagation();
        const primary = options.buttons.find(button => button.primary);
        close(primary?.id ?? options.buttons[options.buttons.length - 1]?.id ?? '');
      }
    };
    keyHandler = onKeyDown;
    window.addEventListener('keydown', onKeyDown, true);

    document.body.appendChild(overlay);
    const primary = buttons[options.buttons.findIndex(button => button.primary)];
    (primary ?? buttons[buttons.length - 1])?.focus();
  });
}

export async function message(
  messageText: string,
  options: MessageDialogOptions = {},
): Promise<void> {
  const okLabel = options.okLabel ?? (await dialogLabel('dialog.confirm.ok', 'OK'));
  await showPageDialog({
    title: options.title,
    message: messageText,
    kind: options.kind,
    buttons: [{ id: 'ok', label: okLabel, primary: true }],
  });
}

export async function ask(
  messageText: string,
  options: ConfirmDialogOptions = {},
): Promise<boolean> {
  return confirm(messageText, options);
}

export async function confirm(
  messageText: string,
  options: ConfirmDialogOptions = {},
): Promise<boolean> {
  const [okLabel, cancelLabel] = await Promise.all([
    options.okLabel ?? dialogLabel('dialog.confirm.ok', 'OK'),
    options.cancelLabel ?? dialogLabel('dialog.confirm.cancel', 'Cancel'),
  ]);
  const answer = await showPageDialog({
    title: options.title,
    message: messageText,
    kind: options.kind,
    buttons: [
      {
        id: 'cancel',
        label: cancelLabel,
      },
      {
        id: 'ok',
        label: okLabel,
        primary: true,
      },
    ],
  });
  return answer === 'ok';
}
