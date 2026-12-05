/**
 * Drop-in for `@tauri-apps/plugin-log` on the gpui-webview host.
 *
 * Records go to the host log (the same stream the page console forwarder
 * reaches). They must NOT be echoed back into `console.*`: the web UI patches
 * the console to forward warn/error into this module, so echoing would recurse
 * (console.error → plugin-log → console.error → …) and flood the IPC channel.
 */
import { invokeHost } from './runtime';

export type LogLevel = 'trace' | 'debug' | 'info' | 'warn' | 'error';

export function trace(message: string): Promise<void> {
  void invokeHost('plugin:log|log', { level: 'trace', message }).catch(() => undefined);
  return Promise.resolve();
}

export function debug(message: string): Promise<void> {
  void invokeHost('plugin:log|log', { level: 'debug', message }).catch(() => undefined);
  return Promise.resolve();
}

export function info(message: string): Promise<void> {
  void invokeHost('plugin:log|log', { level: 'info', message }).catch(() => undefined);
  return Promise.resolve();
}

export function warn(message: string): Promise<void> {
  void invokeHost('plugin:log|log', { level: 'warn', message }).catch(() => undefined);
  return Promise.resolve();
}

export function error(message: string): Promise<void> {
  void invokeHost('plugin:log|log', { level: 'error', message }).catch(() => undefined);
  return Promise.resolve();
}

export async function attachConsole(): Promise<void> {
  // The gpui host already forwards page console output; nothing to attach.
}
