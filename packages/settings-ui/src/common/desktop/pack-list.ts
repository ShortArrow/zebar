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

/**
 * Returns the path of the page that shows `updatedPack`, when the page of
 * the pack `shownPackId` no longer does.
 *
 * A custom pack's ID is its name, so a saved rename moves the pack to
 * another path. Returns `undefined` when the pack kept its ID.
 */
export function pagePathAfterUpdate(
  shownPackId: string,
  updatedPack: WidgetPack,
): string | undefined {
  return updatedPack.id === shownPackId
    ? undefined
    : `/packs/${updatedPack.id}`;
}
