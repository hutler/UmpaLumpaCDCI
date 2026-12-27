import {ForbiddenError} from './api.ts';

// Schedule the next poll after completion. A manual refresh after a mutation
// supersedes a pending read and waits for a new one without overlapping it.
export function poll<T>(
  interval: number,
  read: (signal: AbortSignal) => Promise<T>,
  accept: (result: T) => void,
  reject: (error: unknown) => void,
) {
  const controller = new AbortController();
  const {signal} = controller;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let running: Promise<void> | undefined;
  let requested = false;

  async function loop() {
    do {
      requested = false;
      try {
        const result = await read(signal);
        if (!signal.aborted && !requested) accept(result);
      } catch (error) {
        if (!signal.aborted && !requested) reject(error);
        if (error instanceof ForbiddenError && !requested) stop();
      }
    } while (requested && !signal.aborted);
    running = undefined;
    if (!signal.aborted) timer = setTimeout(refresh, interval);
  }

  function refresh() {
    if (signal.aborted) return;
    if (running) {
      requested = true;
      return running;
    }
    clearTimeout(timer);
    running = loop();
    return running;
  }

  function stop() {
    controller.abort();
    clearTimeout(timer);
  }

  void refresh();
  return {refresh, stop};
}
