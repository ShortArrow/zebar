import type { WidgetPack } from 'zebar';

/**
 * Returns `packs` without the widget `widgetName` of the pack `packId`.
 * Other packs are returned as they are.
 */
export function withoutWidget(
  packs: WidgetPack[],
  packId: string,
  widgetName: string,
): WidgetPack[] {
  return packs.map(pack =>
    pack.id === packId
      ? {
          ...pack,
          widgets: pack.widgets.filter(
            widgetConfig => widgetConfig.name !== widgetName,
          ),
        }
      : pack,
  );
}
