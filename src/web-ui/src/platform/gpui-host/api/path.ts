/**
 * Drop-in for `@tauri-apps/api/path` on the gpui-webview host.
 *
 * Directory answers come from the host (one `path.dir` request per directory);
 * `join`/`resolve` are pure string joins. The host is Linux in this milestone,
 * so separators follow POSIX; the seam stays here if a Windows host is added.
 */
import { invokeHost } from '../runtime';

export const sep = '/';

export const delimiter = ':';

function normalize(parts: string[]): string {
  const joined = parts
    .filter(part => typeof part === 'string' && part.length > 0)
    .join(sep)
    .replace(/\/{2,}/g, '/');
  return joined.length > 0 ? joined : sep;
}

export async function join(...parts: string[]): Promise<string> {
  return normalize(parts);
}

export async function resolve(...parts: string[]): Promise<string> {
  return normalize(parts);
}

export function basename(path: string, ext?: string): string {
  const cleaned = path.replace(/\/+$/, '');
  const name = cleaned.slice(cleaned.lastIndexOf('/') + 1);
  return ext && name.endsWith(ext) ? name.slice(0, -ext.length) : name;
}

export function dirname(path: string): string {
  const cleaned = path.replace(/\/+$/, '');
  const index = cleaned.lastIndexOf('/');
  return index <= 0 ? sep : cleaned.slice(0, index);
}

export function extname(path: string): string {
  const name = basename(path);
  const index = name.lastIndexOf('.');
  return index <= 0 ? '' : name.slice(index);
}

function hostDir(kind: string, fallback: string): Promise<string> {
  return invokeHost<string>('path.dir', { kind }).then(
    value => (typeof value === 'string' ? value : fallback),
    () => fallback,
  );
}

export function homeDir(): Promise<string> {
  return hostDir('home', '/root');
}

export function downloadDir(): Promise<string> {
  return hostDir('download', '/root/Downloads');
}

export function appDataDir(): Promise<string> {
  return hostDir('appData', '/root/.local/share/openbitfun');
}

export function appConfigDir(): Promise<string> {
  return hostDir('appConfig', '/root/.config/openbitfun');
}

export function appCacheDir(): Promise<string> {
  return hostDir('appCache', '/root/.cache/openbitfun');
}

export function appLocalDataDir(): Promise<string> {
  return hostDir('appData', '/root/.local/share/openbitfun');
}

export function tempDir(): Promise<string> {
  return hostDir('temp', '/tmp');
}

export function desktopDir(): Promise<string> {
  return hostDir('desktop', '/root/Desktop');
}

export function documentDir(): Promise<string> {
  return hostDir('document', '/root/Documents');
}

export function pictureDir(): Promise<string> {
  return hostDir('picture', '/root/Pictures');
}

export function videoDir(): Promise<string> {
  return hostDir('video', '/root/Videos');
}

export function audioDir(): Promise<string> {
  return hostDir('audio', '/root/Music');
}

export function dataDir(): Promise<string> {
  return appDataDir();
}

export function configDir(): Promise<string> {
  return appConfigDir();
}

export function cacheDir(): Promise<string> {
  return appCacheDir();
}

export function logDir(): Promise<string> {
  return hostDir('log', '/root/.local/share/openbitfun/logs');
}
