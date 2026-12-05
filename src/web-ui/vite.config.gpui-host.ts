/**
 * T9 host build configuration: the stock OpenBitFun web-ui build with
 * `@tauri-apps/*` resolved to the thin gpui-webview adapter.
 *
 * The original `vite.config.ts` is imported, not modified: this wrapper only
 * prepends resolve aliases and redirects the output so the desktop dist stays
 * untouched. Toolchain and all other build settings are unchanged.
 *
 * Usage (from src/web-ui):
 *   pnpm exec vite build --config vite.config.gpui-host.ts
 * or repository-wide via the root script `pnpm run build:gpui-host`
 * (r7-webview T2). Like `build:web`, it runs the stock production mode and
 * assumes the root prebuild generation (copy-assets/generate-all) has run in
 * this checkout; the output lands in the repository root dist-gpui-host/ for
 * the dtkasset:// custom protocol to serve.
 */
import path from 'node:path';
import { defineConfig, type ConfigEnv, type UserConfig } from 'vite';
import baseConfig from './vite.config';

const adapter = (file: string) => path.resolve(__dirname, 'src/platform/gpui-host', file);

/** Every `@tauri-apps/*` specifier imported by the web UI. */
const TAURI_PACKAGES = [
  ['api/core', 'api/core.ts'],
  ['api/event', 'api/event.ts'],
  ['api/window', 'api/window.ts'],
  ['api/webview', 'api/webview.ts'],
  ['api/path', 'api/path.ts'],
  ['api/dpi', 'api/dpi.ts'],
  ['api/app', 'api/app.ts'],
  ['plugin-dialog', 'plugin-dialog.ts'],
  ['plugin-fs', 'plugin-fs.ts'],
  ['plugin-opener', 'plugin-opener.ts'],
  ['plugin-log', 'plugin-log.ts'],
  ['plugin-clipboard-manager', 'plugin-clipboard-manager.ts'],
  ['plugin-notification', 'plugin-notification.ts'],
] as const;

export default defineConfig(async (env: ConfigEnv): Promise<UserConfig> => {
  const base =
    typeof baseConfig === 'function'
      ? await (baseConfig as (env: ConfigEnv) => Promise<UserConfig> | UserConfig)(env)
      : baseConfig;
  const existingAliases = Array.isArray(base.resolve?.alias) ? base.resolve.alias : [];
  const tauriAliases = TAURI_PACKAGES.map(([specifier, file]) => ({
    find: new RegExp(`^@tauri-apps/${specifier}$`),
    replacement: adapter(file),
  }));
  return {
    ...base,
    resolve: {
      ...base.resolve,
      alias: [...tauriAliases, ...existingAliases],
    },
    build: {
      ...base.build,
      // Separate output: the stock desktop build owns ../../dist.
      outDir: path.resolve(__dirname, '../../dist-gpui-host'),
      emptyOutDir: true,
    },
  };
});
