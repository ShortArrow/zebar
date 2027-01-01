export interface ShellEmission {
  pid: number;
  event: ShellEvent;
}

export interface ShellExitStatus {
  exitCode: number | null;
  signal: number | null;
}

type ShellEvent =
  | { type: 'stdout' | 'stderr'; data: string | Uint8Array }
  | { type: 'error'; data: string }
  | { type: 'terminated'; data: ShellExitStatus };

type Callback<T> = (data: T) => void;

/**
 * Spawns a process and passes its events on to the callbacks.
 *
 * Listens before it spawns, as a process can write and even end before the
 * app has answered the spawn. Events that arrive until then are kept, and
 * are passed on once the caller had the chance to register callbacks right
 * after awaiting this function.
 *
 * @throws - If the process could not be spawned.
 */
export async function spawnWithEvents<TOutput extends string | Uint8Array>(
  listen: (callback: Callback<ShellEmission>) => Promise<() => void>,
  spawn: () => Promise<number>,
) {
  const stdoutCallbacks: Callback<TOutput>[] = [];
  const stderrCallbacks: Callback<TOutput>[] = [];
  const exitCallbacks: Callback<ShellExitStatus>[] = [];

  let keptEmissions: ShellEmission[] | null = [];
  let processId: number | null = null;

  const unlisten = await listen(emission => {
    if (keptEmissions) {
      keptEmissions.push(emission);
    } else {
      passOn(emission);
    }
  });

  function passOn({ pid, event }: ShellEmission) {
    if (pid !== processId) {
      return;
    }

    switch (event.type) {
      case 'stdout':
        stdoutCallbacks.forEach(callback =>
          callback(event.data as TOutput),
        );
        break;
      case 'stderr':
        stderrCallbacks.forEach(callback =>
          callback(event.data as TOutput),
        );
        break;
      case 'terminated':
        unlisten();
        exitCallbacks.forEach(callback => callback(event.data));
        break;
    }
  }

  function passOnKept() {
    const emissions = keptEmissions ?? [];
    keptEmissions = null;

    for (const emission of emissions) {
      try {
        passOn(emission);
      } catch (err) {
        console.error(err);
      }
    }
  }

  try {
    processId = await spawn();
  } catch (err) {
    unlisten();
    throw err;
  }

  setTimeout(passOnKept);

  return {
    processId,
    onStdout: (callback: Callback<TOutput>) => {
      stdoutCallbacks.push(callback);
    },
    onStderr: (callback: Callback<TOutput>) => {
      stderrCallbacks.push(callback);
    },
    onExit: (callback: Callback<ShellExitStatus>) => {
      exitCallbacks.push(callback);
    },
  };
}
