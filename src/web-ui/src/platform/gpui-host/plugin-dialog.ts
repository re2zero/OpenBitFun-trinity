/**
 * Drop-in for `@tauri-apps/plugin-dialog` on the gpui-webview host.
 *
 * Requests keep the plugin's command names (`plugin:dialog|open`, …) so the
 * host handler table mirrors the Tauri side one-for-one. The host owns the
 * native dialogs (gpui file prompts / DTK message boxes).
 */
import { invokeHost } from './runtime';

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

export async function open(options: OpenDialogOptions = {}): Promise<string | string[] | null> {
  return invokeHost('plugin:dialog|open', { options });
}

export async function save(options: SaveDialogOptions = {}): Promise<string | null> {
  return invokeHost('plugin:dialog|save', { options });
}

export async function message(message: string, options: MessageDialogOptions = {}): Promise<void> {
  await invokeHost('plugin:dialog|message', { message, options });
}

export async function ask(message: string, options: ConfirmDialogOptions = {}): Promise<boolean> {
  const answer = await invokeHost<boolean>('plugin:dialog|ask', { message, options }).catch(() => false);
  return answer === true;
}

export async function confirm(message: string, options: ConfirmDialogOptions = {}): Promise<boolean> {
  const answer = await invokeHost<boolean>('plugin:dialog|confirm', { message, options }).catch(() => false);
  return answer === true;
}
