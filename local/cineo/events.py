"""A small thread-safe SSE bus fed by the core's film events."""

from __future__ import annotations

import json
import queue
import threading
import time
from typing import Any


class EventBus:
    def __init__(self, max_queue: int = 200) -> None:
        self._subscribers: set[queue.Queue] = set()
        self._lock = threading.Lock()
        self._max = max_queue

    def subscribe(self) -> queue.Queue:
        q: queue.Queue = queue.Queue(maxsize=self._max)
        with self._lock:
            self._subscribers.add(q)
        return q

    def unsubscribe(self, q: queue.Queue) -> None:
        with self._lock:
            self._subscribers.discard(q)

    def publish(self, event: str, payload: dict[str, Any] | None = None) -> bool:
        body = dict(payload or {})
        body.setdefault("v", 1)
        body.setdefault("at", int(time.time() * 1000))
        with self._lock:
            subscribers = tuple(self._subscribers)
        for q in subscribers:
            try:
                q.put_nowait((event, body))
            except queue.Full:
                try:
                    q.get_nowait()
                except queue.Empty:
                    pass
                try:
                    q.put_nowait((event, body))
                except queue.Full:
                    pass
        return True

    def hello_payload(self) -> dict[str, Any]:
        return {
            "events": ["hello", "jobs.changed", "media.changed", "project.changed",
                       "script.changed", "timeline.changed", "shoot.changed"],
            "v": 1,
            "at": int(time.time() * 1000),
        }


def install_core_events(film_events: Any, bus: EventBus) -> None:
    """Route the core's path-free event hints into the local SSE bus."""
    if film_events is None or not hasattr(film_events, "_send"):
        return

    def send(event: str, payload: dict[str, Any]) -> bool:
        return bus.publish(event, payload)

    film_events._send = send


def sse_line(event: str, payload: dict[str, Any]) -> str:
    return f"event: {event}\ndata: {json.dumps(payload, ensure_ascii=False, separators=(',', ':'))}\n\n"
