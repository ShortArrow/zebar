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

/** A pack shown on the page of `/packs/<pageId>`. */
export type PackOnPage = { pageId: string; pack: WidgetPack };

/**
 * Returns the pack that the page `/packs/<pageId>` shows, given what it
 * showed last.
 *
 * A saved rename changes the pack's ID in `packs` before the page moves to
 * the path of the new ID. Until then the page keeps showing the pack,
 * which is known by its folder: a rename does not change that.
 */
export function packOnPage(
  packs: WidgetPack[] | undefined,
  pageId: string,
  last?: PackOnPage,
): PackOnPage | undefined {
  const shownDir =
    last?.pageId === pageId ? last.pack.directoryPath : undefined;

  const pack =
    packs?.find(pack => pack.id === pageId) ??
    packs?.find(pack => pack.directoryPath === shownDir);

  return pack && { pageId, pack };
}

/** The fields of a pack that the pack form saves. */
export type PackFields = {
  name: string;
  version: string;
  description: string;
  tags: string[];
  previewImages: string[];
  repositoryUrl: string;
};

/**
 * Returns what a save of the pack form sends: the form's fields and
 * nothing else of `form`.
 *
 * The pack's widgets are left out, so that the save keeps the widgets the
 * app has now and does not write back the list this window loaded.
 */
export function packFieldsToSave(form: PackFields): PackFields {
  return {
    name: form.name,
    version: form.version,
    description: form.description,
    tags: form.tags,
    previewImages: form.previewImages,
    repositoryUrl: form.repositoryUrl,
  };
}

/**
 * Runs `save` and, when it fails, hands the failure to `report` rather
 * than rejecting.
 *
 * Returns what `save` gave, or `undefined` after a failure.
 */
export async function reportingFailure<T>(
  save: () => Promise<T>,
  report: (err: unknown) => void,
): Promise<T | undefined> {
  try {
    return await save();
  } catch (err) {
    report(err);
    return undefined;
  }
}

/**
 * Saves a pack through `save` and, when the save gave the pack another
 * ID, moves the page from the pack's old path to its new one.
 *
 * The old path is replaced rather than left in the history, since no pack
 * is shown there any more. The page moves only if `currentPath` still
 * gives the pack's old path when the save answers: a person who has opened
 * another page in the meantime stays there.
 *
 * A save that fails is handed to `reportFailure` and moves nothing.
 */
export async function saveAndFollowRename(args: {
  shownPackId: string;
  save: () => Promise<WidgetPack>;
  reportFailure: (err: unknown) => void;
  currentPath: () => string;
  navigate: (path: string, options: { replace: boolean }) => void;
}): Promise<void> {
  const updatedPack = await reportingFailure(
    args.save,
    args.reportFailure,
  );

  if (!updatedPack) {
    return;
  }

  const newPath = pagePathAfterUpdate(args.shownPackId, updatedPack);

  if (newPath && args.currentPath() === `/packs/${args.shownPackId}`) {
    args.navigate(newPath, { replace: true });
  }
}

/** Name of the event by which the app tells of a `PackDataStayed`. */
export const PACK_DATA_STAYED_EVENT = 'pack-data-stayed';

/** Browser data of a renamed pack that stayed under the pack's old ID. */
export type PackDataStayed = {
  oldId: string;
  newId: string;
  oldDir: string;
  oldDirExists: boolean;
};

/**
 * Returns the words that tell a person that the saved data of a renamed
 * pack was not moved, where it most likely is and where the steps to get
 * it back are. They are in the README, since the notice closes before a
 * person could follow them. When the old folder is not there, the words
 * give no place and do not say that data was there: the pack may never
 * have had any.
 */
export function packDataStayedNotice(stayed: PackDataStayed): {
  title: string;
  description: string;
} {
  const title = `The saved data of the pack renamed from ${stayed.oldId} to ${stayed.newId} was not moved.`;

  if (!stayed.oldDirExists) {
    return {
      title,
      description: `There is no folder ${stayed.oldDir} to take the data from; Zebar's log has the reason. If the pack had saved data, follow "How do I get back a pack's saved data?" in the FAQ of the README of github.com/ShortArrow/zebar.`,
    };
  }

  return {
    title,
    description: `The saved data is most likely in ${stayed.oldDir}. Before making the copy that begins the steps, do not move or rename anything there. To recover it, follow "How do I get back a pack's saved data?" in the FAQ of the README of github.com/ShortArrow/zebar.`,
  };
}
