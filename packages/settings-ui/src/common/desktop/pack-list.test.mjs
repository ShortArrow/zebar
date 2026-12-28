import assert from 'node:assert/strict';
import test from 'node:test';

import { withoutWidget } from './pack-list.ts';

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
