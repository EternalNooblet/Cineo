export type CineoEventType =
  | "hello"
  | "jobs.changed"
  | "media.changed"
  | "project.changed"
  | "script.changed"
  | "timeline.changed"
  | "shoot.changed"
  | "poll";

export type CineoEvent = {
  type: CineoEventType | string;
  data: Record<string, unknown>;
};

type Listener = (event: CineoEvent) => void;

const listeners = new Set<Listener>();
let source: EventSource | null = null;
let pollTimer: number | null = null;
let reconnectTimer: number | null = null;
let started = false;

function emit(type: string, data: Record<string, unknown>): void {
  for (const listener of listeners) {
    try {
      listener({ type, data });
    } catch {
      /* a listener never breaks the stream */
    }
  }
}

function startPolling(): void {
  if (pollTimer !== null) return;
  pollTimer = window.setInterval(() => emit("poll", {}), 5000);
}

function stopPolling(): void {
  if (pollTimer === null) return;
  window.clearInterval(pollTimer);
  pollTimer = null;
}

function connect(): void {
  if (source || reconnectTimer !== null) return;
  try {
    source = new EventSource("/events");
  } catch {
    startPolling();
    return;
  }
  const types = [
    "hello",
    "jobs.changed",
    "media.changed",
    "project.changed",
    "script.changed",
    "timeline.changed",
    "shoot.changed"
  ];
  for (const type of types) {
    source.addEventListener(type, (event) => {
      let data: Record<string, unknown> = {};
      try {
        data = JSON.parse((event as MessageEvent).data);
      } catch {
        data = {};
      }
      emit(type, data);
    });
  }
  source.onopen = () => {
    stopPolling();
  };
  source.onerror = () => {
    source?.close();
    source = null;
    startPolling();
    if (reconnectTimer === null) {
      reconnectTimer = window.setTimeout(() => {
        reconnectTimer = null;
        connect();
      }, 15000);
    }
  };
}

export function startEvents(): void {
  if (started) return;
  started = true;
  connect();
}

export function onEvent(listener: Listener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function debounce<T extends (...args: never[]) => void>(fn: T, ms = 250): T {
  let timer: number | null = null;
  return ((...args: never[]) => {
    if (timer !== null) window.clearTimeout(timer);
    timer = window.setTimeout(() => fn(...args), ms);
  }) as T;
}
