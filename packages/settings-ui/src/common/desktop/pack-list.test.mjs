import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import test from 'node:test';

import {
  PACK_DATA_STAYED_EVENT,
  packDataStayedNotice,
  packFieldsToSave,
  packOnPage,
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

function packIn(directoryPath, id) {
  return { ...pack(id, []), directoryPath };
}

test('a page shows the pack whose ID its path gives', () => {
  const packs = [packIn('/a', 'first'), packIn('/b', 'second')];

  assert.equal(packOnPage(packs, 'second').pack, packs[1]);
  assert.equal(packOnPage(packs, 'third'), undefined);
  assert.equal(packOnPage(undefined, 'first'), undefined);
});

test('between a rename and the move to the new path the page keeps its pack', () => {
  const other = packIn('/b', 'other');
  const renamed = packIn('/a', 'second');
  const before = packOnPage([packIn('/a', 'first'), other], 'first');

  const listChanged = packOnPage([renamed, other], 'first', before);
  const listChangedAgain = packOnPage(
    [renamed, other],
    'first',
    listChanged,
  );
  const pageMoved = packOnPage(
    [renamed, other],
    'second',
    listChangedAgain,
  );

  assert.equal(listChanged.pack, renamed);
  assert.equal(listChangedAgain.pack, renamed);
  assert.equal(pageMoved.pack, renamed);
});

test('a new pack under the old name is shown before the renamed pack', () => {
  const before = packOnPage([packIn('/a', 'first')], 'first');
  const renamed = packIn('/a', 'second');
  const created = packIn('/b', 'first');

  assert.equal(
    packOnPage([renamed, created], 'first', before).pack,
    created,
  );
});

test('a pack that was deleted is no longer on its page', () => {
  const before = packOnPage([packIn('/a', 'first')], 'first');

  assert.equal(
    packOnPage([packIn('/b', 'other')], 'first', before),
    undefined,
  );
});

test('a path that gives no pack does not show the pack of the page before', () => {
  const packs = [packIn('/a', 'first')];
  const before = packOnPage(packs, 'first');

  assert.equal(packOnPage(packs, 'missing', before), undefined);
});

test('the pack page and its form go by the pack and not by its ID', () => {
  const source = file =>
    readFileSync(
      new URL(`../../user-packs/${file}`, import.meta.url),
      'utf8',
    );

  // An ID changes with a rename: a page or form that goes by it starts
  // anew and loses the focus.
  assert.match(
    source('WidgetPackPage.tsx'),
    /last =>\s*packOnPage\(userPacks\.allPacks\(\), params\.packId, last\)/,
  );
  assert.doesNotMatch(
    source('WidgetPackPage.tsx'),
    /[!=]== params\.packId/,
  );
  assert.match(
    source('WidgetPackForm.tsx'),
    /\(\) => props\.pack\.directoryPath,\s*\(dir, prevDir\) => \{\s*if \(dir !== prevDir\)/,
  );

  // A keyed `Show` builds the form again on every change of the list.
  assert.match(
    source('WidgetPackPage.tsx'),
    /<Show when=\{selectedPack\(\)\}>/,
  );
  assert.match(
    source('WidgetPackPage.tsx'),
    /const shownPackId = selectedPack\(\)\.id;/,
  );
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

test('data that stayed is told with where it is and where the steps to get it back are', () => {
  const notice = packDataStayedNotice({
    oldId: 'first',
    newId: 'third',
    oldDir: 'C:\\cache\\first',
    oldDirExists: true,
  });

  assert.deepEqual(notice, {
    title:
      'The saved data of the pack renamed from first to third was not moved.',
    description:
      'The saved data is most likely in C:\\cache\\first. Before making the copy that begins the steps, do not move or rename anything there. To recover it, follow "How do I get back a pack\'s saved data?" in the FAQ of the README of github.com/ShortArrow/zebar.',
  });
});

test('the question that the notice names is in the README, with or without the old folder', () => {
  const readme = readFileSync(
    new URL('../../../../../README.md', import.meta.url),
    'utf8',
  );
  const faq = readme.split(/^## .*FAQ$/m)[1].split(/^## /m)[0];

  for (const oldDirExists of [true, false]) {
    const { description } = packDataStayedNotice({
      oldId: 'first',
      newId: 'third',
      oldDir: 'C:\\cache\\first',
      oldDirExists,
    });
    const [, question] = description.match(/"(.+)"/);

    assert.ok(faq.includes(`**Q: ${question}**`), question);
  }
});

test('a move that failed with no old folder is told with where the steps are, and without a claim that data was there', () => {
  const notice = packDataStayedNotice({
    oldId: 'first',
    newId: 'third',
    oldDir: 'C:\\cache\\first',
    oldDirExists: false,
  });

  assert.deepEqual(notice, {
    title:
      'The saved data of the pack renamed from first to third was not moved.',
    description:
      'There is no folder C:\\cache\\first to take the data from; Zebar\'s log has the reason. If the pack had saved data, follow "How do I get back a pack\'s saved data?" in the FAQ of the README of github.com/ShortArrow/zebar.',
  });
});

test('the app sends the notice of data that stayed under the name the settings window listens for', () => {
  const read = path =>
    readFileSync(new URL(path, import.meta.url), 'utf8');
  const factory = read('../../../../desktop/src/widget_factory.rs');
  const main = read('../../../../desktop/src/main.rs');
  const listener = read('./UserPacksContext.tsx');

  assert.ok(
    factory.includes(
      `pub const PACK_DATA_STAYED_EVENT: &str = "${PACK_DATA_STAYED_EVENT}";`,
    ),
  );
  assert.match(
    main,
    /emit_to\(\s*"settings",\s*PACK_DATA_STAYED_EVENT,\s*stayed,?\s*\)/,
  );
  assert.match(
    listener,
    /listen\(\s*PACK_DATA_STAYED_EVENT,[\s\S]{0,120}?packDataStayedNotice\(event\.payload\)/,
  );
});
