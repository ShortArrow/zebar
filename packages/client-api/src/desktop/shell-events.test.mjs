import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { transformSync } from 'esbuild';

/** Imports a TypeScript file also on Node versions that cannot do so. */
async function importTs(name) {
  const source = readFileSync(new URL(name, import.meta.url), 'utf8');
  const { code } = transformSync(source, { loader: 'ts' });
  return import(`data:text/javascript,${encodeURIComponent(code)}`);
}

const { spawnWithEvents } = await importTs('./shell-events.ts');

/** An app that sends `events` of the process before it answers the spawn. */
function appThatSendsEarly(processId, events) {
  let listener = null;
  return {
    isListening: () => listener !== null,
    send: event => listener?.({ pid: processId, event }),
    listen: async callback => {
      listener = callback;
      return () => (listener = null);
    },
    spawn: async () => {
      events.forEach(event => listener?.({ pid: processId, event }));
      return processId;
    },
  };
}

const ready = { type: 'stdout', data: 'ready' };
const ended = { type: 'terminated', data: { exitCode: 0, signal: null } };

test('output sent before the spawn is answered reaches the callback', async () => {
  const app = appThatSendsEarly(7, [ready, ended]);
  const got = [];

  const spawned = await spawnWithEvents(app.listen, app.spawn);
  spawned.onStdout(line => got.push(line));
  spawned.onExit(status => got.push(status.exitCode));
  await new Promise(resolve => setTimeout(resolve, 5));

  assert.deepEqual(got, ['ready', 0]);
  assert.equal(app.isListening(), false);
});

test('output of another process is not passed on', async () => {
  const app = appThatSendsEarly(7, []);
  const got = [];

  const spawned = await spawnWithEvents(async callback => {
    callback({ pid: 8, event: ready });
    return app.listen(callback);
  }, app.spawn);
  spawned.onStdout(line => got.push(line));
  await new Promise(resolve => setTimeout(resolve, 5));
  app.send({ type: 'stdout', data: 'later' });

  assert.deepEqual(got, ['later']);
});

test('a spawn that fails stops listening and passes its error on', async () => {
  const app = appThatSendsEarly(7, []);

  await assert.rejects(
    spawnWithEvents(app.listen, async () => {
      throw new Error('no permission');
    }),
    /no permission/,
  );
  assert.equal(app.isListening(), false);
});

test('a callback that throws does not hold back the later events', async t => {
  const app = appThatSendsEarly(7, [ready, ended]);
  const logged = t.mock.method(console, 'error', () => {});
  const got = [];

  const spawned = await spawnWithEvents(app.listen, app.spawn);
  spawned.onStdout(() => {
    throw new Error('bad line');
  });
  spawned.onExit(status => got.push(status.exitCode));
  await new Promise(resolve => setTimeout(resolve, 5));

  assert.deepEqual(got, [0]);
  assert.equal(app.isListening(), false);
  assert.equal(logged.mock.callCount(), 1);
});
