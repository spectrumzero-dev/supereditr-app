import type { EventName, EventPayloads } from "./ipc-names";

type Subscribe = <E extends EventName>(
  event: E,
  handle: (payload: EventPayloads[E]) => void,
) => Promise<() => void>;

/** A mounted window can disappear while Tauri is still registering a listener. */
export function subscriptions(subscribe: Subscribe) {
  const stops: Array<() => void> = [];
  let closed = false;
  function listen<E extends EventName>(event: E, handle: (payload: EventPayloads[E]) => void) {
    if (closed) return;
    subscribe(event, (payload) => {
      if (!closed) handle(payload);
    }).then((stop) => {
      if (closed) stop();
      else stops.push(stop);
    });
  }
  function close() {
    closed = true;
    for (const stop of stops.splice(0)) stop();
  }
  return { listen, close };
}
