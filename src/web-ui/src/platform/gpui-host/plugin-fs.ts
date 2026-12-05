/**
 * Drop-in for `@tauri-apps/plugin-fs` on the gpui-webview host.
 *
 * Binary payloads cross the JSON IPC channel as base64. The host handler
 * performs the actual file IO (there is no `file://` fs access here because
 * the page origin is the host's custom scheme).
 */
import { invokeHost } from './runtime';

export type FileContents = string | Uint8Array | ArrayBuffer | number[];

function toBase64(bytes: Uint8Array): string {
  let binary = '';
  const chunk = 0x8000;
  for (let offset = 0; offset < bytes.length; offset += chunk) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + chunk));
  }
  return btoa(binary);
}

function fromBase64(value: string): Uint8Array {
  const binary = atob(value);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index);
  }
  return bytes;
}

function normalize(contents: FileContents): { kind: 'text'; text: string } | { kind: 'binary'; base64: string } {
  if (typeof contents === 'string') {
    return { kind: 'text', text: contents };
  }
  if (contents instanceof Uint8Array) {
    return { kind: 'binary', base64: toBase64(contents) };
  }
  if (contents instanceof ArrayBuffer) {
    return { kind: 'binary', base64: toBase64(new Uint8Array(contents)) };
  }
  return { kind: 'binary', base64: toBase64(Uint8Array.from(contents)) };
}

export async function writeFile(path: string, contents: FileContents): Promise<void> {
  await invokeHost('plugin:fs|writeFile', { path, contents: normalize(contents) });
}

export async function writeTextFile(
  path: string,
  contents: string,
  _options?: Record<string, unknown>,
): Promise<void> {
  await invokeHost('plugin:fs|writeTextFile', { path, contents });
}

export async function readFile(path: string): Promise<Uint8Array> {
  const value = await invokeHost<string>('plugin:fs|readFile', { path }).catch(() => '');
  return fromBase64(typeof value === 'string' ? value : '');
}

export async function readTextFile(path: string): Promise<string> {
  const value = await invokeHost<string>('plugin:fs|readTextFile', { path }).catch(() => null);
  return typeof value === 'string' ? value : '';
}

export async function mkdir(path: string, options?: { recursive?: boolean }): Promise<void> {
  await invokeHost('plugin:fs|mkdir', { path, options: options ?? {} });
}

export async function remove(path: string, options?: { recursive?: boolean }): Promise<void> {
  await invokeHost('plugin:fs|remove', { path, options: options ?? {} });
}

export async function rename(oldPath: string, newPath: string): Promise<void> {
  await invokeHost('plugin:fs|rename', { oldPath, newPath });
}

export async function exists(path: string): Promise<boolean> {
  const value = await invokeHost<boolean>('plugin:fs|exists', { path }).catch(() => false);
  return value === true;
}

export async function readDir(path: string): Promise<Array<{ name: string; isDirectory: boolean; isFile: boolean }>> {
  const value = await invokeHost<Array<{ name: string; isDirectory: boolean; isFile: boolean }>>(
    'plugin:fs|readDir',
    { path },
  ).catch(() => []);
  return Array.isArray(value) ? value : [];
}
