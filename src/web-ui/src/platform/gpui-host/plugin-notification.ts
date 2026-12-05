/** Drop-in for `@tauri-apps/plugin-notification` on the gpui-webview host. */
import { invokeHost } from './runtime';

export interface Options {
  title: string;
  body?: string;
}

export interface Action {
  id: string;
  title: string;
}

export interface Attachment {
  id: number;
  url: string;
}

export interface Schedule {
  at?: Date | { kind: 'interval'; interval: number };
}

let granted = false;

export async function sendNotification(options: Options | string): Promise<void> {
  const payload = typeof options === 'string' ? { title: options } : options;
  await invokeHost('plugin:notification|send', payload);
}

export async function requestPermission(): Promise<'granted' | 'denied'> {
  const answer = await invokeHost<'granted' | 'denied'>('plugin:notification|requestPermission').catch(
    () => 'granted' as const,
  );
  granted = answer === 'granted';
  return granted ? 'granted' : 'denied';
}

export async function isPermissionGranted(): Promise<boolean> {
  return granted;
}
