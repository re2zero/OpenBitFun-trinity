import type { AppearanceSurfaceDescriptor } from '@/infrastructure/appearance';

/** The floating spotlight sheet hosted in its own frameless window. */
export const spotlightAppearanceDescriptor: AppearanceSurfaceDescriptor = {
  id: 'spotlight',
  parts: [{ id: 'surface' }],
};
