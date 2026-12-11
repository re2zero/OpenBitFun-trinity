/** Drop-in for `@tauri-apps/api/dpi` on the gpui-webview host. */
import { invokeHost } from '../runtime';

export class LogicalSize {
  constructor(
    public width: number,
    public height: number,
  ) {}
}

export class PhysicalSize {
  constructor(
    public width: number,
    public height: number,
  ) {}
}

export class LogicalPosition {
  constructor(
    public x: number,
    public y: number,
  ) {}
}

export class PhysicalPosition {
  constructor(
    public x: number,
    public y: number,
  ) {}
}

export type Size = LogicalSize | PhysicalSize;
export type Position = LogicalPosition | PhysicalPosition;

/** Ask the host for its window scale factor (defaults to 1). */
export async function scaleFactor(): Promise<number> {
  const value = await invokeHost<number>('window.scaleFactor').catch(() => 1);
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 1;
}
