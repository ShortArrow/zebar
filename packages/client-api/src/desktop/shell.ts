import { listen } from '@tauri-apps/api/event';
import {
  desktopCommands,
  type ShellCommandOptions,
  type ShellExecOutput,
  type ShellSpawnOptions,
} from './desktop-commands';
import { spawnWithEvents, type ShellEmission } from './shell-events';

/**
 * Executes a shell command and waits for completion.
 *
 * @example
 * ```ts
 * const curl = await zebar.shellExec('curl', 'https://www.google.com');
 * console.log(curl.stdout);
 * ```
 *
 * @param {string} command - Path to program executable, or program name
 * (if in $PATH).
 * @param {string | string[]} args - Arguments to pass to the program.
 * @param {Object} options - Spawn options (optional).
 * @throws - If shell permissions are missing.
 */
export async function shellExec<
  TOutput extends string | Uint8Array = string,
>(
  program: string,
  args?: string | string[],
  options?: ShellCommandOptions,
): Promise<ShellExecOutput<TOutput>> {
  return await desktopCommands.shellExec(program, args, options);
}

/**
 * Starts a shell command without waiting for completion. Allows for
 * interaction with the spawned process, such as sending input and killing
 * the process.
 *
 * @example
 * ```ts
 * const ping = await zebar.shellSpawn('ping', '127.0.0.1 -n 10 -w 3000');
 * ping.onStdout(output => console.log('stdout', output));
 * ping.onStderr(output => console.log('stderr', output));
 * ping.onExit(output => console.log('exit', output));
 *
 * // Interacting with the process.
 * ping.write('Hello, world!');
 * ping.kill();
 *
 * // A helper that is of no use without the widget.
 * await zebar.shellSpawn('my-helper', [], { stopWithWidget: true });
 * ```
 *
 * @param {string} command - Path to program executable, or program name
 * (if in $PATH).
 * @param {string | string[]} args - Arguments to pass to the program.
 * @param {Object} options - Spawn options (optional).
 * @throws - If shell permissions are missing.
 */
export async function shellSpawn<
  TOutput extends string | Uint8Array = string,
>(
  program: string,
  args?: string | string[],
  options?: ShellSpawnOptions,
): Promise<ShellProcess<TOutput>> {
  const spawned = await spawnWithEvents<TOutput>(
    callback =>
      listen<ShellEmission>('shell-emit', event =>
        callback(event.payload),
      ),
    () => desktopCommands.shellSpawn(program, args, options),
  );

  return {
    ...spawned,
    kill: () => desktopCommands.shellKill(spawned.processId),
    write: data => desktopCommands.shellWrite(spawned.processId, data),
  };
}

export interface ShellProcess<
  TOutput extends string | Uint8Array = string,
> {
  processId: number;
  onStdout: (callback: (line: TOutput) => void) => void;
  onStderr: (callback: (line: TOutput) => void) => void;
  onExit: (
    callback: (status: {
      exitCode: number | null;
      signal: number | null;
    }) => void,
  ) => void;
  kill: () => void;
  write: (data: string | Uint8Array) => void;
}
