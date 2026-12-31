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
  newDir: string;
};

/** Returns the last name in a path of Windows, macOS or Linux. */
function lastNameOf(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}

/**
 * Returns the words that tell a person that the saved data of a renamed
 * pack was not moved, where it is and how to get it back. The steps hold
 * only while the pack keeps the name it was given: after another rename
 * they would put the data under a name the pack no longer has. The old
 * folder is to get the name of the folder that is moved away, which is
 * free then; the pack's own name can be that of another folder. When the
 * old folder is not there, the words give neither a place nor steps,
 * since following them would leave the pack without its folder, and do
 * not say that data was there: the pack may never have had any.
 */
export function packDataStayedNotice(stayed: PackDataStayed): {
  title: string;
  description: string;
} {
  const title = `The saved data of the pack renamed from ${stayed.oldId} to ${stayed.newId} was not moved.`;

  if (!stayed.oldDirExists) {
    return {
      title,
      description: `There is no folder ${stayed.oldDir} to take it from. Zebar's log has the reason.`,
    };
  }

  return {
    title,
    description: `It is still in ${stayed.oldDir}. Only while the pack is still named ${stayed.newId}: to use the data, quit Zebar, move the folder ${stayed.newDir} away and rename the first folder to ${lastNameOf(stayed.newDir)}. If the pack has been renamed again, do not follow these steps.`,
  };
}
