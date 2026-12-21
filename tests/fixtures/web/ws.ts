const BASE = "/ws/base";

export function open(base: string, t: string, url: string) {
  const a = new WebSocket("/ws/a");
  const b = new WebSocket(`${base}/ws/b?token=${t}`);
  const c = new WebSocket("wss://example.test/ws/c");
  const d = new WebSocket(BASE);
  const e = new EventSource(`/api/events/${t}`);
  const f = new WebSocket(`ws://${base}/ws/f/${t}`);
  const g = new WebSocket(url);
  const h = new WebSocket(`${base}`);
  const i = new WebSocket(`${proto}://${base}/ws/i`);
  const j = new WebSocket("ws://localhost:3000");
  const k = new WebSocket("ws://localhost:3000/ws/k");
  return [a, b, c, d, e, f, g, h, i, j, k];
}
