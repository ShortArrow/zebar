import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import test from 'node:test';

import {
  packDataStayedNotice,
  packFieldsToSave,
  pagePathAfterUpdate,
  reportingFailure,
  saveAndFollowRename,
  withoutWidget,
} from './pack-list.ts';

function pack(id, widgetNames) {
  return { id, widgets: widgetNames.map(name => ({ name })) };
}

function widgetNames(packs, packId) {
  return packs
    .find(pack => pack.id === packId)
    .widgets.map(widget => widget.name);
}

test('the widget is removed from the pack it was deleted from', () => {
  const packs = [pack('first', ['main', 'side'])];

  const result = withoutWidget(packs, 'first', 'main');

  assert.deepEqual(widgetNames(result, 'first'), ['side']);
});

test('a widget of the same name in another pack is kept', () => {
  const packs = [pack('first', ['main']), pack('second', ['main'])];

  const result = withoutWidget(packs, 'first', 'main');

  assert.deepEqual(widgetNames(result, 'first'), []);
  assert.deepEqual(widgetNames(result, 'second'), ['main']);
});

test('a pack saved under a new name is shown at the page of that name', () => {
  assert.equal(
    pagePathAfterUpdate('first', pack('third', [])),
    '/packs/third',
  );
});

test('a pack saved under the name it had stays on its page', () => {
  assert.equal(pagePathAfterUpdate('first', pack('first', [])), undefined);
});

function recordedMoves() {
  const moves = [];
  return {
    moves,
    navigate: (path, options) => moves.push({ path, options }),
  };
}

test('after a saved rename the page moves to the new name and drops the old path', async () => {
  const { moves, navigate } = recordedMoves();

  await saveAndFollowRename({
    shownPackId: 'first',
    save: async () => pack('third', []),
    currentPath: () => '/packs/first',
    navigate,
  });

  assert.deepEqual(moves, [
    { path: '/packs/third', options: { replace: true } },
  ]);
});

test('after a save that keeps the name the page does not move', async () => {
  const { moves, navigate } = recordedMoves();

  await saveAndFollowRename({
    shownPackId: 'first',
    save: async () => pack('first', []),
    currentPath: () => '/packs/first',
    navigate,
  });

  assert.deepEqual(moves, []);
});

test('a rename saved after the person opened another page does not move them', async () => {
  const { moves, navigate } = recordedMoves();
  let path = '/packs/first';
  let finishSave;

  const saving = saveAndFollowRename({
    shownPackId: 'first',
    save: () => new Promise(resolve => (finishSave = resolve)),
    currentPath: () => path,
    navigate,
  });

  path = '/packs/second';
  finishSave(pack('third', []));
  await saving;

  assert.deepEqual(moves, []);
});

test('a save of the pack form sends the form fields and not the widgets the window loaded', () => {
  const fields = {
    name: 'first',
    version: '0.0.0',
    description: 'A pack.',
    tags: ['bar'],
    previewImages: ['preview.png'],
    repositoryUrl: 'https://example.com/first',
  };

  const sent = packFieldsToSave({
    ...pack('first', ['main']),
    type: 'custom',
    ...fields,
  });

  assert.deepEqual(sent, fields);
});

test('a save that works gives its result and reports nothing', async () => {
  const failures = [];

  const result = await reportingFailure(
    async () => 'saved',
    err => failures.push(err),
  );

  assert.equal(result, 'saved');
  assert.deepEqual(failures, []);
});

test('a save that fails is reported once and is not rejected', async () => {
  const failures = [];

  const result = await reportingFailure(
    async () => {
      throw 'Custom widget pack not found: second';
    },
    err => failures.push(err),
  );

  assert.equal(result, undefined);
  assert.deepEqual(failures, ['Custom widget pack not found: second']);
});

test('a pack save that fails is reported and does not move the page', async () => {
  const { moves, navigate } = recordedMoves();
  const failures = [];

  await saveAndFollowRename({
    shownPackId: 'first',
    save: async () => {
      throw 'Custom widget pack not found: first';
    },
    reportFailure: err => failures.push(err),
    currentPath: () => '/packs/first',
    navigate,
  });

  assert.deepEqual(failures, ['Custom widget pack not found: first']);
  assert.deepEqual(moves, []);
});

test('every page call that changes a pack hands its failure to a report', () => {
  const pagesDir = new URL('../../user-packs/', import.meta.url);
  const change =
    /\buserPacks\.(?:createPack|createWidget|updatePack|deletePack|deleteWidget)\b|\bupdateWidgetConfig\(/g;
  const unreported = [];

  for (const file of readdirSync(pagesDir)) {
    if (!file.endsWith('.tsx')) {
      continue;
    }

    const source = readFileSync(new URL(file, pagesDir), 'utf8');

    // A call is reported when it is the body of a function handed to
    // `reportingFailure` or to `saveAndFollowRename` as `save`.
    for (const match of source.matchAll(change)) {
      const before = source.slice(0, match.index);

      if (!/(?:reportingFailure\(|save:)\s*\(\)\s*=>\s*$/.test(before)) {
        unreported.push(`${file}: ${match[0]}`);
      }
    }
  }

  assert.deepEqual(unreported, []);
});

test('data that stayed under the old name is told with where it is and what to do', () => {
  const notice = packDataStayedNotice({
    oldId: 'first',
    newId: 'third',
    oldDir: 'C:\\cache\\first',
    newDir: 'C:\\cache\\third',
  });

  assert.deepEqual(notice, {
    title: 'The saved data of pack third was not moved.',
    description:
      'It is still in C:\\cache\\first. To use it, quit Zebar, move the folder C:\\cache\\third away and rename the first folder to third.',
  });
});
