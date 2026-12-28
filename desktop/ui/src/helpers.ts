export type LayoutNode =
  | { kind: "leaf"; pane: number }
  | { kind: "split"; dir: "vertical" | "horizontal"; ratio: number; first: LayoutNode; second: LayoutNode };

export interface Rect { x: number; y: number; width: number; height: number; }
export interface Pane {
  id: number;
  kind: "shell" | "web" | "component";
  title: string;
  agent: string | null;
  state: "active" | "waiting" | "idle" | "error" | "exited";
  urls: string[];
  floating: boolean;
  url?: string;
  shell?: number | null;
  show_shell?: boolean;
  lines?: string[];
}
export interface View {
  session: string;
  tabs: string[];
  active_tab: number;
  focus: number;
  zoomed: boolean;
  mode: "tile" | "scroll" | "canvas";
  root: LayoutNode | null;
  panes: Pane[];
  attached: number;
  detached: boolean;
  remotes: { name: string; kind: string; target: string }[];
  notifications: { level: string; message: string; at: number }[];
}
export interface Placement extends Rect { id: number; }

export const GAP = 8;

export function leaves(node: LayoutNode | null): number[] {
  if (!node) return [];
  return node.kind === "leaf" ? [node.pane] : [...leaves(node.first), ...leaves(node.second)];
}

export function computeLayout(
  root: LayoutNode | null,
  mode: View["mode"],
  zoomed: boolean,
  focus: number,
  width: number,
  height: number,
): { placements: Placement[]; contentWidth: number } {
  const ids = leaves(root);
  if (!root || ids.length === 0) return { placements: [], contentWidth: width };
  if (zoomed && ids.includes(focus)) {
    return { placements: [{ id: focus, x: 0, y: 0, width, height }], contentWidth: width };
  }
  if (mode === "scroll") {
    const column = ids.length === 1 ? width : Math.max(320, Math.min(width, (width - GAP) * 0.62));
    const placements = ids.map((id, i) => ({
      id, x: i * (column + GAP), y: 0, width: column, height,
    }));
    return { placements, contentWidth: ids.length * column + (ids.length - 1) * GAP };
  }
  const placements: Placement[] = [];
  const walk = (node: LayoutNode, r: Rect) => {
    if (node.kind === "leaf") {
      placements.push({ id: node.pane, ...r });
      return;
    }
    const ratio = Number.isFinite(node.ratio) ? Math.min(0.9, Math.max(0.1, node.ratio)) : 0.5;
    if (node.dir === "vertical") {
      const first = Math.max(0, (r.width - GAP) * ratio);
      walk(node.first, { ...r, width: first });
      walk(node.second, { ...r, x: r.x + first + GAP, width: Math.max(0, r.width - first - GAP) });
    } else {
      const first = Math.max(0, (r.height - GAP) * ratio);
      walk(node.first, { ...r, height: first });
      walk(node.second, { ...r, y: r.y + first + GAP, height: Math.max(0, r.height - first - GAP) });
    }
  };
  walk(root, { x: 0, y: 0, width, height });
  return { placements, contentWidth: width };
}

export function clipRect(a: Rect, b: Rect): Rect | null {
  const x = Math.max(a.x, b.x);
  const y = Math.max(a.y, b.y);
  const right = Math.min(a.x + a.width, b.x + b.width);
  const bottom = Math.min(a.y + a.height, b.y + b.height);
  if (right - x < 1 || bottom - y < 1) return null;
  return { x, y, width: right - x, height: bottom - y };
}

export function webBounds(
  slot: Rect,
  viewport: Rect,
  pane: Pick<Pane, "show_shell">,
  overlayOpen: boolean,
): { bounds: Rect; visible: boolean } {
  const clipped = clipRect(slot, viewport);
  return {
    bounds: clipped ?? { x: 0, y: 0, width: 0, height: 0 },
    visible: clipped !== null && !pane.show_shell && !overlayOpen,
  };
}

export function normalizeWebUrl(input: string): string | null {
  let s = input.trim();
  if (!s) return null;
  if (/^(localhost|127\.0\.0\.1|\[::1\])(:\d+)?([/?#]|$)/i.test(s)) s = "http://" + s;
  if (!/^https?:\/\//i.test(s)) return null;
  if (/[\s\\\u0000-\u001f\u007f]/.test(s)) return null;
  try {
    const u = new URL(s);
    if ((u.protocol !== "http:" && u.protocol !== "https:") || !u.hostname) return null;
    return u.href;
  } catch {
    return null;
  }
}

export function detectUrls(text: string): string[] {
  const clean = text.replace(/\u001b\[[0-9;?]*[ -/]*[@-~]/g, "");
  const out: string[] = [];
  const add = (s: string) => {
    const n = normalizeWebUrl(s);
    if (n && !out.includes(n)) out.push(n);
  };
  for (const m of clean.matchAll(/https?:\/\/[^\s<>"')\]]+/gi)) {
    add(m[0].replace(/[.,;]+$/, ""));
  }
  for (const m of clean.matchAll(/(?:localhost|127\.0\.0\.1|0\.0\.0\.0):(\d{2,5})/g)) {
    const port = Number(m[1]);
    if (port > 0 && port <= 65535) add("http://127.0.0.1:" + port);
  }
  return out;
}

export function mergeUrls(...lists: string[][]): string[] {
  const out: string[] = [];
  for (const list of lists) {
    for (const item of list) {
      const n = normalizeWebUrl(item);
      if (n && !out.includes(n)) out.push(n);
    }
  }
  return out;
}

export function encodeText(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary);
}

export function encodeBinary(binary: string): string {
  return btoa(binary);
}

export function decodeBase64(data: string): Uint8Array {
  const binary = atob(data);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
  return out;
}

export interface OutputChunk {
  pane: number;
  data: string;
  cursor: number;
  reset: boolean;
  exited: boolean;
  restored?: string;
}

export interface TerminalSink {
  reset(): void;
  write(data: Uint8Array | string): void;
}

export function applyOutput(sink: TerminalSink, chunk: OutputChunk): number {
  if (chunk.reset) {
    sink.reset();
    if (chunk.restored) {
      sink.write(chunk.restored.replace(/\r?\n/g, "\r\n"));
      sink.write("\r\n\u001b[2m── restored snapshot ──\u001b[0m\r\n");
    }
  }
  if (chunk.data) sink.write(decodeBase64(chunk.data));
  return chunk.cursor;
}

export function terminalIds(view: Pick<View, "panes">): number[] {
  const ids: number[] = [];
  for (const p of view.panes) {
    if (p.kind === "shell") ids.push(p.id);
    if (p.kind === "web" && typeof p.shell === "number") ids.push(p.shell);
  }
  return ids;
}

export function uniqueName(base: string, existing: string[]): string {
  if (!existing.includes(base)) return base;
  for (let i = 2; ; i++) {
    const n = base + "-" + i;
    if (!existing.includes(n)) return n;
  }
}

export type Shortcut =
  | "flip" | "help" | "shell" | "shell-down" | "web" | "zoom"
  | "next" | "prev" | "tile" | "scroll" | "snapshot" | "detach";

export const SHORTCUTS: { keys: string; action: Shortcut; label: string }[] = [
  { keys: "Alt+W", action: "flip", label: "Flip between web page and its shell" },
  { keys: "Alt+N", action: "shell", label: "Split: new shell to the right" },
  { keys: "Alt+Shift+N", action: "shell-down", label: "Split: new shell below" },
  { keys: "Alt+B", action: "web", label: "Open a web pane" },
  { keys: "Alt+Z", action: "zoom", label: "Zoom or unzoom focused pane" },
  { keys: "Alt+]", action: "next", label: "Focus next pane" },
  { keys: "Alt+[", action: "prev", label: "Focus previous pane" },
  { keys: "Alt+1", action: "tile", label: "Tile layout" },
  { keys: "Alt+2", action: "scroll", label: "Scroll layout" },
  { keys: "Alt+S", action: "snapshot", label: "Save or restore snapshots" },
  { keys: "Alt+D", action: "detach", label: "Detach (keep processes running)" },
  { keys: "F1", action: "help", label: "Keyboard shortcuts" },
];

export function shortcutFor(e: {
  key: string; code: string; altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean;
}): Shortcut | null {
  if (e.key === "F1" && !e.altKey && !e.ctrlKey && !e.metaKey) return "help";
  if (!e.altKey || e.ctrlKey || e.metaKey) return null;
  if (e.shiftKey) return e.code === "KeyN" ? "shell-down" : null;
  const map: Record<string, Shortcut> = {
    KeyW: "flip", KeyN: "shell", KeyB: "web", KeyZ: "zoom",
    BracketRight: "next", BracketLeft: "prev", Digit1: "tile", Digit2: "scroll",
    KeyS: "snapshot", KeyD: "detach",
  };
  return map[e.code] ?? null;
}
