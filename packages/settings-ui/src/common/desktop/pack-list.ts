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

/**
 * Saves a pack through `save` and, when the save gave the pack another
 * ID, moves the page from the pack's old path to its new one.
 *
 * The old path is replaced rather than left in the history, since no pack
 * is shown there any more. The page moves only if `currentPath` still
 * gives the pack's old path when the save answers: a person who has opened
 * another page in the meantime stays there.
 */
export async function saveAndFollowRename(args: {
  shownPackId: string;
  save: () => Promise<WidgetPack>;
  currentPath: () => string;
  navigate: (path: string, options: { replace: boolean }) => void;
}): Promise<void> {
  const updatedPack = await args.save();
  const newPath = pagePathAfterUpdate(args.shownPackId, updatedPack);

  if (newPath && args.currentPath() === `/packs/${args.shownPackId}`) {
    args.navigate(newPath, { replace: true });
  }
}
