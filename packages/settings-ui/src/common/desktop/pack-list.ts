import type { WidgetPack } from 'zebar';

/**
 * Returns `packs` without the widget `widgetName`.
 */
export function withoutWidget(
  packs: WidgetPack[],
  widgetName: string,
): WidgetPack[] {
  return packs.map(pack => {
    return {
      ...pack,
      widgets: pack.widgets.filter(
        widgetConfig => widgetConfig.name !== widgetName,
      ),
    };
  });
}
