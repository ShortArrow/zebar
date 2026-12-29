import assert from 'node:assert/strict';
import test from 'node:test';

import {
  pagePathAfterUpdate,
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
