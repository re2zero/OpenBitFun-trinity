/**
 * Drop-in for `@tauri-apps/plugin-log` on the gpui-webview host.
 *
 * The web UI installs a console forwarder of its own; this module only mirrors
 * the same records to the host log so native-side diagnostics stay complete.
 */
import { invokeHost } from './runtime';

export type LogLevel = 'trace' | 'debug' | 'info' | 'warn' | 'error';

function hostLog(level: LogLevel, message: string): Promise<void> {
  return invokeHost('plugin:log|log', { level, message }).then(
    () => undefined,
    () => undefined,
  );
}

function mirror(level: LogLevel, message: string): void {
  const sink = console[level] ?? console.log;
  try {
    sink.call(console, message);
  } catch {
    // console may be patched; host logging still proceeds.
  }
  void hostLog(level, message);
}

export function trace(message: string): Promise<void> {
  mirror('trace', message);
  return Promise.resolve();
}

export function debug(message: string): Promise<void> {
  mirror('debug', message);
  return Promise.resolve();
}

export function info(message: string): Promise<void> {
  mirror('info', message);
  return Promise.resolve();
}

export function warn(message: string): Promise<void> {
  mirror('warn', message);
  return Promise.resolve();
}

export function error(message: string): Promise<void> {
  mirror('error', message);
  return Promise.resolve();
}

export async function attachConsole(): Promise<void> {
  // The gpui host already forwards page console output; nothing to attach.
}
