import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { WebglAddon } from "@xterm/addon-webgl";
import "@xterm/xterm/css/xterm.css";
import {
  SHORTCUTS, applyOutput, computeLayout, encodeBinary, encodeText, leaves, mergeUrls,
  normalizeWebUrl, shortcutFor, terminalIds, uniqueName, webBounds,
  type OutputChunk, type Pane, type Rect, type Shortcut, type View,
} from "./helpers.ts";

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;

interface Term {
  term: Terminal;
  fit: FitAddon;
  el: HTMLElement;
  cursor: number | null;
  input: Promise<unknown>;
  size: string;
}
interface Card {
  el: HTMLElement;
  title: HTMLElement;
  badge: HTMLElement;
  body: HTMLElement;
  slot: HTMLElement;
  address: HTMLInputElement | null;
  flip: HTMLButtonElement | null;
  links: HTMLElement;
  linksKey: string;
  kind: Pane["kind"];
}

let view: View | null = null;
let attached = false;
let generation = 0;
let sessions: string[] = [];
let ports: { pane: number; url: string }[] = [];
const terms = new Map<number, Term>();
const cards = new Map<number, Card>();
let syncFrame = 0;
let lastSync = "";
let syncChain: Promise<unknown> = Promise.resolve();
let lastFocus = -1;
let lastSession = "";
let selectOpen = false;
let overlayKind: string | null = null;

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K, cls = "", text = "",
): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text) e.textContent = text;
  return e;
}
function button(text: string, title: string, fn: () => void, cls = ""): HTMLButtonElement {
  const b = el("button", cls, text);
  b.title = title;
  b.setAttribute("aria-label", title);
  b.addEventListener("click", (e) => { e.stopPropagation(); fn(); });
  return b;
}
function showError(e: unknown) {
  $("error-text").textContent = String(e);
  $("error").hidden = false;
  scheduleSync();
}
function clearError() {
  $("error").hidden = true;
  $("error-text").textContent = "";
}
async function act<T = unknown>(cmd: string, args: Record<string, unknown> = {}, refresh = true): Promise<T | undefined> {
  try {
    const result = await invoke<T>(cmd, args);
    if (refresh) await refreshView();
    return result;
  } catch (e) {
    showError(e);
    return undefined;
  }
}

function rect(e: Element): Rect {
  const r = e.getBoundingClientRect();
  return { x: r.left, y: r.top, width: r.width, height: r.height };
}

function resetWorkspace() {
  generation++;
  for (const t of terms.values()) t.term.dispose();
  terms.clear();
  cards.clear();
  $("canvas").replaceChildren();
  ports = [];
  lastSync = "";
  lastFocus = -1;
}

function setAttached(value: boolean) {
  attached = value;
  $("detached").hidden = value;
  $("workspace").hidden = !value;
  $("detach-label").textContent = value ? "Detach" : "Detached";
  $("detach").classList.toggle("off", !value);
  for (const id of ["add-shell", "add-web", "snapshot", "layout-tile", "layout-scroll"]) {
    ($<HTMLButtonElement>(id)).disabled = !value;
  }
}

async function connect() {
  try {
    const v = await invoke<View>("connect");
    resetWorkspace();
    setAttached(true);
    clearError();
    render(v);
    await refreshSessions();
  } catch (e) {
    setAttached(false);
    showError(e);
  }
}

async function refreshSessions() {
  try {
    const r = await invoke<{ sessions: { name: string }[] }>("list_sessions");
    sessions = r.sessions.map((s) => s.name);
    const select = $<HTMLSelectElement>("sessions");
    const key = JSON.stringify([sessions, view?.session]);
    if (select.dataset.key === key) return;
    select.dataset.key = key;
    select.replaceChildren(...sessions.map((s) => {
      const o = el("option", "", s);
      o.value = s;
      return o;
    }));
    if (view) select.value = view.session;
  } catch (e) {
    showError(e);
  }
}

let refreshing: Promise<void> | null = null;
let refreshAgain = false;
async function refreshView(): Promise<void> {
  if (!attached) return;
  if (refreshing) {
    refreshAgain = true;
    return refreshing;
  }
  const gen = generation;
  refreshing = (async () => {
    do {
      refreshAgain = false;
      try {
        const v = await invoke<View>("get_status");
        if (gen === generation && attached) render(v);
      } catch (e) {
        if (gen === generation && attached) showError(e);
      }
    } while (refreshAgain && gen === generation && attached);
  })();
  try {
    await refreshing;
  } finally {
    refreshing = null;
  }
}

function ensureTerm(id: number): Term {
  const existing = terms.get(id);
  if (existing) return existing;
  const host = el("div", "terminal");
  const term = new Terminal({
    scrollback: 5000,
    fontSize: 13,
    fontFamily: '"JetBrains Mono", "SF Mono", Menlo, Consolas, "DejaVu Sans Mono", monospace',
    cursorBlink: true,
    theme: {
      background: "#17191c",
      foreground: "#d8d6d0",
      cursor: "#a8c7b5",
      selectionBackground: "#3b4a45",
      black: "#17191c",
      red: "#e08b83",
      green: "#a3c4a8",
      yellow: "#d8bf8a",
      blue: "#91afd0",
      magenta: "#bfa4cc",
      cyan: "#8fc1c2",
      white: "#d8d6d0",
    },
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  const t: Term = { term, fit, el: host, cursor: null, input: Promise.resolve(), size: "" };
  const send = (data: string) => {
    t.input = t.input
      .then(() => invoke("send_pty_input", { pane: id, data }))
      .catch(showError);
  };
  term.onData((d) => send(encodeText(d)));
  term.onBinary((d) => send(encodeBinary(d)));
  term.attachCustomKeyEventHandler((e) => shortcutFor(e) === null);
  terms.set(id, t);
  return t;
}

function mountTerm(t: Term, parent: HTMLElement) {
  if (t.el.parentElement !== parent) parent.appendChild(t.el);
  if (!t.term.element) {
    t.term.open(t.el);
    try {
      const webgl = new WebglAddon();
      webgl.onContextLoss(() => webgl.dispose());
      t.term.loadAddon(webgl);
    } catch {
      // The default renderer remains available when WebGL is not.
    }
  }
}

function fitTerm(id: number) {
  const t = terms.get(id);
  if (!t || !t.term.element || !t.el.isConnected) return;
  if (t.el.clientWidth < 10 || t.el.clientHeight < 10 || t.el.hidden) return;
  try {
    t.fit.fit();
  } catch {
    return;
  }
  const size = t.term.cols + "x" + t.term.rows;
  if (size !== t.size) {
    t.size = size;
    invoke("resize_pty", { pane: id, cols: t.term.cols, rows: t.term.rows }).catch(() => {
      t.size = "";
    });
  }
}

function focusedPane(): Pane | undefined {
  return view?.panes.find((p) => p.id === view?.focus);
}

function createCard(p: Pane): Card {
  const card = el("section", "pane");
  card.dataset.pane = String(p.id);
  const head = el("div", "pane-head");
  const title = el("span", "pane-title");
  const badge = el("span", "badge");
  head.append(title, badge, el("span", "spacer"));
  const body = el("div", "pane-body");
  const slot = el("div", "web-slot");
  const links = el("div", "pane-links");
  links.hidden = true;
  let address: HTMLInputElement | null = null;
  let flip: HTMLButtonElement | null = null;

  if (p.kind === "web") {
    flip = button("Flip", "Flip between web page and shell (Alt+W)", () => void flipPane(p.id));
    head.append(flip);
  }
  head.append(
    button("Zoom", "Zoom pane (Alt+Z)", () => void act("zoom_pane", { pane: p.id })),
    button("×", p.kind === "web" ? "Close web pane and its underlying shell" : "Close pane", () =>
      void act(p.kind === "web" ? "close_web_pane" : "close_pane", { pane: p.id })),
  );

  if (p.kind === "web") {
    const bar = el("form", "address-bar");
    address = el("input");
    address.setAttribute("aria-label", "Web address");
    address.spellcheck = false;
    const input = address;
    bar.append(input);
    bar.append(button("Browser", "Open in system browser", () => {
      const current = view?.panes.find((x) => x.id === p.id);
      if (current?.url) void act("open_external", { url: current.url }, false);
    }));
    bar.addEventListener("submit", (e) => {
      e.preventDefault();
      const url = normalizeWebUrl(input.value);
      if (!url) {
        showError("Only http:// and https:// URLs are allowed.");
        return;
      }
      void act("navigate_web_pane", { pane: p.id, url });
      input.blur();
    });
    card.append(head, bar, body, links);
    body.append(slot);
  } else {
    card.append(head, body, links);
  }
  card.addEventListener("pointerdown", () => {
    if (view && view.focus !== p.id) void act("focus_pane", { pane: p.id });
  });
  observer.observe(card);
  $("canvas").append(card);
  return { el: card, title, badge, body, slot, address, flip, links, linksKey: "", kind: p.kind };
}

function render(v: View) {
  const changedSession = lastSession !== v.session;
  view = v;
  lastSession = v.session;
  const live = new Set(v.panes.map((p) => p.id));
  for (const [id, c] of cards) {
    if (!live.has(id)) {
      observer.unobserve(c.el);
      c.el.remove();
      cards.delete(id);
    }
  }
  const liveTerms = new Set(terminalIds(v));
  for (const [id, t] of terms) {
    if (!liveTerms.has(id)) {
      t.term.dispose();
      t.el.remove();
      terms.delete(id);
    }
  }

  for (const p of v.panes) {
    let c = cards.get(p.id);
    if (!c) {
      c = createCard(p);
      cards.set(p.id, c);
    }
    c.el.classList.toggle("focused", p.id === v.focus);
    c.el.classList.toggle("floating", p.floating);
    c.title.textContent = (p.agent && p.kind === "shell" ? p.agent + " · " : "") + p.title;
    c.title.title = p.title;
    c.badge.textContent = p.state;
    c.badge.className = "badge state-" + p.state;

    if (p.kind === "shell") {
      mountTerm(ensureTerm(p.id), c.body);
    } else if (p.kind === "component") {
      let pre = c.body.querySelector("pre");
      if (!pre) {
        pre = el("pre", "component");
        c.body.append(pre);
      }
      const text = (p.lines ?? []).join("\n");
      if (pre.textContent !== text) pre.textContent = text;
    } else if (p.kind === "web") {
      if (c.address && document.activeElement !== c.address) c.address.value = p.url ?? "";
      c.slot.hidden = !!p.show_shell;
      const valid = p.url ? normalizeWebUrl(p.url) : null;
      c.slot.textContent = valid ? "" : "This page is blocked. Only http:// and https:// URLs can be opened.";
      c.slot.classList.toggle("blocked", !valid);
      if (c.flip) c.flip.textContent = p.show_shell ? "Show web" : "Show shell";
      if (typeof p.shell === "number") {
        const t = ensureTerm(p.shell);
        mountTerm(t, c.body);
        t.el.hidden = !p.show_shell;
      }
    }

    const detected = p.kind === "shell"
      ? mergeUrls(p.urls, ports.filter((x) => x.pane === p.id).map((x) => x.url))
      : [];
    const key = JSON.stringify(detected.slice(-4));
    if (key !== c.linksKey) {
      c.linksKey = key;
      c.links.replaceChildren();
      for (const url of detected.slice(-4)) {
        c.links.append(button(
          "Open " + url.replace(/^https?:\/\//, ""),
          "Open " + url + " as a web pane over this shell (Alt+W flips back)",
          () => void act("open_web_pane", { url, pair: p.id }),
          "link",
        ));
      }
      c.links.hidden = detected.length === 0;
    }
  }

  for (const mode of ["tile", "scroll"]) {
    $("layout-" + mode).classList.toggle("active", v.mode === mode);
    $("layout-" + mode).setAttribute("aria-pressed", String(v.mode === mode));
  }

  const remotes = $("remotes");
  remotes.replaceChildren(
    el("span", "badge host", "local"),
    ...v.remotes.map((r) => {
      const b = el("span", "badge host", r.name);
      b.title = r.kind + ": " + r.target;
      return b;
    }),
  );
  const agents = $("agents");
  const states = ["active", "waiting", "idle", "error", "exited"] as const;
  agents.replaceChildren(...states.map((s) => {
    const count = v.panes.filter((p) => p.kind === "shell" && p.state === s).length;
    const b = el("span", "badge state-" + s + (count ? "" : " zero"), s + " " + count);
    b.title = count + " shell pane(s) " + s;
    return b;
  }));

  const tabs = $("tabs");
  const tabKey = JSON.stringify([v.tabs, v.active_tab, v.session]);
  if (tabs.dataset.key !== tabKey) {
    tabs.dataset.key = tabKey;
    tabs.replaceChildren(
      ...v.tabs.map((name, index) => button(name, "Switch to tab " + name,
        () => void act("tab_action", { action: "select", index }),
        "tab" + (index === v.active_tab ? " active" : ""))),
      button("+", "New tab", () => void act("tab_action", { action: "new" }), "tab"),
    );
    if (v.tabs.length > 1) {
      tabs.append(button("Close tab", "Close current tab and its panes",
        () => void act("tab_action", { action: "close" }), "tab close-tab"));
    }
  }

  let empty = $("canvas").querySelector(".empty");
  if (!v.root) {
    if (!empty) {
      empty = el("div", "empty");
      empty.append(el("p", "", "This tab is empty."),
        button("+ Shell", "Create a shell", () => void act("split_pane", {}), "primary"));
      $("canvas").append(empty);
    }
  } else {
    empty?.remove();
  }

  layout();
  if (changedSession || lastFocus !== v.focus) {
    const previous = lastFocus;
    lastFocus = v.focus;
    if (v.mode === "scroll") {
      cards.get(v.focus)?.el.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
    if (!overlayKind && (previous !== -1 || changedSession)) focusTerminal(v.focus, previous !== -1);
  }
  scheduleSync();
}

function focusTerminal(id: number, onlyIfTerminal: boolean) {
  const p = view?.panes.find((x) => x.id === id);
  if (!p) return;
  const active = document.activeElement;
  if (onlyIfTerminal && active instanceof HTMLInputElement) return;
  const tid = p.kind === "shell" ? p.id : p.kind === "web" && p.show_shell ? p.shell : null;
  if (typeof tid === "number") terms.get(tid)?.term.focus();
}

function layout() {
  if (!view) return;
  const ws = $("workspace");
  const style = getComputedStyle(ws);
  const width = Math.max(0, ws.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight));
  const height = Math.max(0, ws.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom));
  const result = computeLayout(view.root, view.mode, view.zoomed, view.focus, width, height);
  const canvas = $("canvas");
  canvas.style.width = result.contentWidth + "px";
  canvas.style.height = height + "px";
  const shown = new Set(result.placements.map((p) => p.id));
  for (const [id, c] of cards) c.el.hidden = !shown.has(id);
  for (const p of result.placements) {
    const c = cards.get(p.id);
    if (!c) continue;
    Object.assign(c.el.style, {
      left: p.x + "px", top: p.y + "px", width: p.width + "px", height: p.height + "px",
    });
  }
  for (const id of terms.keys()) fitTerm(id);
  scheduleSync();
}

function scheduleSync() {
  if (syncFrame) return;
  syncFrame = requestAnimationFrame(() => {
    syncFrame = 0;
    void syncWebs();
  });
}

function syncWebs(force = false): Promise<unknown> {
  if (!attached || !view) return syncChain;
  const ws = rect($("workspace"));
  const viewport = {
    x: Math.max(0, ws.x), y: Math.max(0, ws.y),
    width: Math.min(ws.width, window.innerWidth), height: Math.min(ws.height, window.innerHeight),
  };
  const hidden = overlayKind !== null || selectOpen || document.hidden;
  const panes = view.panes.filter((p) => p.kind === "web").map((p) => {
    const c = cards.get(p.id);
    if (!c || c.el.hidden) {
      return { pane: p.id, bounds: { x: 0, y: 0, width: 0, height: 0 }, visible: false };
    }
    return { pane: p.id, ...webBounds(rect(c.slot), viewport, p, hidden) };
  });
  const key = JSON.stringify([generation, panes]);
  if (!force && key === lastSync) return syncChain;
  lastSync = key;
  if (panes.length === 0) return syncChain;
  const gen = generation;
  syncChain = syncChain.then(async () => {
    if (gen !== generation || !attached) return;
    try {
      await invoke("sync_web_pane_bounds", { panes });
    } catch (e) {
      showError(e);
    }
  });
  return syncChain;
}

const observer = new ResizeObserver(() => {
  for (const id of terms.keys()) fitTerm(id);
  scheduleSync();
});

async function flipPane(id?: number) {
  let p = id !== undefined ? view?.panes.find((x) => x.id === id) : focusedPane();
  if (p && p.kind !== "web" && id === undefined) {
    // If focus is elsewhere, flip the only web pane when there is exactly one.
    const webs = view?.panes.filter((x) => x.kind === "web") ?? [];
    if (webs.length === 1) p = webs[0];
  }
  if (!p || p.kind !== "web") return;
  const target = p.id;
  const result = await act<{ show_shell: boolean; shell: number }>("flip_web_pane", { pane: target });
  if (result?.show_shell) {
    fitTerm(result.shell);
    terms.get(result.shell)?.term.focus();
  }
  await syncWebs(true);
}

function closeOverlay() {
  overlayKind = null;
  $("overlay").hidden = true;
  $("dialog").replaceChildren();
  if (view) focusTerminal(view.focus, false);
  void syncWebs(true);
}

async function openOverlay(kind: string, title: string, build: (d: HTMLElement) => void) {
  overlayKind = kind;
  const d = $("dialog");
  d.replaceChildren();
  const head = el("div", "dialog-head");
  head.append(el("h2", "", title), button("×", "Close dialog", closeOverlay));
  d.append(head);
  build(d);
  // Native webviews are above the DOM, so hide them before showing the dialog.
  await syncWebs(true);
  if (overlayKind !== kind) return;
  $("overlay").hidden = false;
  const first = d.querySelector<HTMLElement>("input, button.primary");
  first?.focus();
}

function promptDialog(
  kind: string, title: string, label: string, initial: string, submit: string,
  onSubmit: (value: string, checked: boolean) => Promise<boolean>,
  checkbox?: string,
) {
  void openOverlay(kind, title, (d) => {
    const form = el("form");
    const lab = el("label", "field");
    lab.append(el("span", "", label));
    const input = el("input");
    input.value = initial;
    input.required = true;
    lab.append(input);
    form.append(lab);
    let check: HTMLInputElement | null = null;
    if (checkbox) {
      const row = el("label", "check");
      check = el("input");
      check.type = "checkbox";
      row.append(check, el("span", "", checkbox));
      form.append(row);
    }
    const err = el("p", "form-error");
    const actions = el("div", "dialog-actions");
    const ok = el("button", "primary", submit);
    ok.type = "submit";
    actions.append(button("Cancel", "Cancel", closeOverlay), ok);
    form.append(err, actions);
    form.addEventListener("submit", async (e) => {
      e.preventDefault();
      try {
        if (await onSubmit(input.value, check?.checked ?? false)) closeOverlay();
      } catch (e) {
        err.textContent = String(e);
      }
    });
    d.append(form);
  });
}

function newSession() {
  promptDialog("session", "New session", "Session name", uniqueName("session", sessions), "Create",
    async (value) => {
      await switchTo("new_session", { sessionName: value.trim() });
      return true;
    });
}

async function switchTo(cmd: string, args: Record<string, unknown>) {
  // Let pending webview updates finish before changing sessions.
  await syncWebs();
  const v = await invoke<View>(cmd, args);
  resetWorkspace();
  setAttached(true);
  clearError();
  render(v);
  await refreshSessions();
}

function openWebDialog() {
  if (!attached) return;
  const f = focusedPane();
  promptDialog("web", "Open web pane", "URL", "http://localhost:3000", "Open",
    async (value, checked) => {
      const url = normalizeWebUrl(value);
      if (!url) throw new Error("Only http:// and https:// URLs are allowed.");
      await invoke("open_web_pane", {
        url,
        pair: checked && f?.kind === "shell" ? f.id : null,
      });
      await refreshView();
      return true;
    },
    f?.kind === "shell" ? "Use the focused shell underneath this web pane" : undefined);
}

async function snapshotsDialog() {
  if (!attached || !view) return;
  let names: string[] = [];
  try {
    names = (await invoke<{ snapshots: string[] }>("list_snapshots")).snapshots;
    await refreshSessions();
  } catch (e) {
    showError(e);
    return;
  }
  const session = view.session;
  await openOverlay("snapshots", "Snapshots", (d) => {
    const form = el("form", "inline-form");
    const input = el("input");
    const safe = session.replace(/[^\p{L}\p{N}_.-]/gu, "-").replace(/^\.+/, "") || "snapshot";
    input.value = uniqueName(safe, names);
    input.setAttribute("aria-label", "Snapshot name");
    const save = el("button", "primary", "Save snapshot");
    save.type = "submit";
    form.append(input, save);
    const err = el("p", "form-error");
    form.addEventListener("submit", async (e) => {
      e.preventDefault();
      try {
        await invoke("snapshot_session", { snapshot: input.value });
        closeOverlay();
      } catch (e) {
        err.textContent = String(e);
      }
    });
    d.append(form, err, el("h3", "", "Restore into a new session"));
    if (!names.length) d.append(el("p", "muted", "No snapshots yet."));
    const list = el("div", "snapshot-list");
    for (const n of names) {
      const row = el("div", "snapshot-row");
      row.append(el("span", "", n), button("Restore", "Restore " + n, async () => {
        try {
          await switchTo("restore_snapshot", {
            snapshot: n, into: uniqueName(n + "-restored", sessions),
          });
          closeOverlay();
        } catch (e) {
          err.textContent = String(e);
        }
      }));
      list.append(row);
    }
    d.append(list);
  });
}

function helpDialog() {
  if (overlayKind === "help") {
    closeOverlay();
    return;
  }
  void openOverlay("help", "Keyboard shortcuts", (d) => {
    const table = el("table", "shortcuts");
    for (const s of SHORTCUTS) {
      const tr = el("tr");
      const k = el("td");
      k.append(el("kbd", "", s.keys));
      tr.append(k, el("td", "", s.label));
      table.append(tr);
    }
    d.append(table, el("p", "muted", "Closing this window detaches spacemux. The background daemon keeps running."));
  });
}

async function detach() {
  if (!attached) {
    await connect();
    return;
  }
  try {
    await syncChain;
    await invoke("detach");
    resetWorkspace();
    setAttached(false);
    $("tabs").replaceChildren();
    delete $("tabs").dataset.key;
  } catch (e) {
    showError(e);
  }
}

function cycleFocus(step: number) {
  if (!view) return;
  const ids = leaves(view.root);
  if (!ids.length) return;
  const i = ids.indexOf(view.focus);
  const next = ids[(i + step + ids.length) % ids.length];
  void act("focus_pane", { pane: next });
}

function runShortcut(s: Shortcut) {
  if (s === "help") {
    helpDialog();
    return;
  }
  if (!attached || overlayKind) return;
  switch (s) {
    case "flip": void flipPane(); break;
    case "shell": void act("split_pane", { pane: view?.root ? view.focus : null, dir: "vertical" }); break;
    case "shell-down": void act("split_pane", { pane: view?.root ? view.focus : null, dir: "horizontal" }); break;
    case "web": openWebDialog(); break;
    case "zoom": if (view?.root) void act("zoom_pane", { pane: view.focus }); break;
    case "next": cycleFocus(1); break;
    case "prev": cycleFocus(-1); break;
    case "tile": void act("set_layout_mode", { mode: "tile" }); break;
    case "scroll": void act("set_layout_mode", { mode: "scroll" }); break;
    case "snapshot": void snapshotsDialog(); break;
    case "detach": void detach(); break;
  }
}

window.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && overlayKind) {
    e.preventDefault();
    closeOverlay();
    return;
  }
  const s = shortcutFor(e);
  if (s) {
    e.preventDefault();
    e.stopPropagation();
    runShortcut(s);
  }
}, true);

$("new-session").addEventListener("click", newSession);
$("add-shell").addEventListener("click", () => runShortcut("shell"));
$("add-web").addEventListener("click", openWebDialog);
$("snapshot").addEventListener("click", () => void snapshotsDialog());
$("detach").addEventListener("click", () => void detach());
$("reattach").addEventListener("click", () => void connect());
$("help").addEventListener("click", helpDialog);
$("error-close").addEventListener("click", () => { clearError(); layout(); });
for (const mode of ["tile", "scroll"]) {
  $("layout-" + mode).addEventListener("click", () => void act("set_layout_mode", { mode }));
}
const sessionSelect = $<HTMLSelectElement>("sessions");
sessionSelect.addEventListener("pointerdown", () => { selectOpen = true; void syncWebs(true); });
sessionSelect.addEventListener("keydown", () => { selectOpen = true; void syncWebs(true); });
const releaseSelect = () => {
  if (selectOpen) {
    selectOpen = false;
    void syncWebs(true);
  }
};
sessionSelect.addEventListener("blur", releaseSelect);
sessionSelect.addEventListener("change", async () => {
  releaseSelect();
  try {
    await switchTo("switch_session", { sessionName: sessionSelect.value });
  } catch (e) {
    showError(e);
  }
});
window.addEventListener("focus", releaseSelect);

new ResizeObserver(() => layout()).observe($("workspace"));
$("workspace").addEventListener("scroll", scheduleSync, { passive: true });
window.addEventListener("resize", () => { layout(); void syncWebs(true); });
document.addEventListener("visibilitychange", () => void syncWebs(true));

async function pollOutput() {
  try {
    if (attached && terms.size) {
      const gen = generation;
      const requested = [...terms.entries()].map(([pane, t]) => ({ pane, cursor: t.cursor }));
      const r = await invoke<{ panes: OutputChunk[] }>("poll_pane_output", { panes: requested });
      if (gen === generation) {
        for (const chunk of r.panes) {
          const t = terms.get(chunk.pane);
          if (t) t.cursor = applyOutput(t.term, chunk);
        }
      }
    }
  } catch {
    // Status polling reports connection errors; avoid flooding the UI.
  } finally {
    setTimeout(() => void pollOutput(), 60);
  }
}

async function pollStatus() {
  try {
    if (attached) {
      await refreshView();
      await refreshSessions();
    }
  } finally {
    setTimeout(() => void pollStatus(), 700);
  }
}

async function pollPorts() {
  try {
    if (attached) {
      const gen = generation;
      const r = await invoke<{ ports: { pane: number; url: string }[] }>("get_ports");
      if (gen === generation) ports = r.ports;
    }
  } catch {
    // Port scanning is best effort; lsof may not be installed.
  } finally {
    setTimeout(() => void pollPorts(), 4000);
  }
}

async function start() {
  if (!("__TAURI_INTERNALS__" in window)) {
    setAttached(false);
    $("detached").hidden = true;
    showError("Open spacemux with the desktop app. This interface needs the Tauri backend.");
    return;
  }
  await listen("spacemux-changed", () => void refreshView());
  await listen("spacemux-help", () => helpDialog());
  await listen("spacemux-resize", () => { layout(); void syncWebs(true); });
  await connect();
  void pollOutput();
  void pollStatus();
  void pollPorts();
}
void start();
