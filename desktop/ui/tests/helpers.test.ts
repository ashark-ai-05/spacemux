import test from "node:test";
import assert from "node:assert/strict";
import {
  applyOutput, computeLayout, decodeBase64, detectUrls, encodeText, mergeUrls,
  normalizeWebUrl, shortcutFor, terminalIds, uniqueName, webBounds,
  type LayoutNode, type View,
} from "../src/helpers.ts";

const tree: LayoutNode = {
  kind: "split", dir: "vertical", ratio: 0.5,
  first: { kind: "leaf", pane: 1 },
  second: {
    kind: "split", dir: "horizontal", ratio: 0.5,
    first: { kind: "leaf", pane: 2 },
    second: { kind: "leaf", pane: 3 },
  },
};

test("tile layout follows the daemon split tree", () => {
  const { placements, contentWidth } = computeLayout(tree, "tile", false, 1, 1008, 608);
  assert.deepEqual(placements, [
    { id: 1, x: 0, y: 0, width: 500, height: 608 },
    { id: 2, x: 508, y: 0, width: 500, height: 300 },
    { id: 3, x: 508, y: 308, width: 500, height: 300 },
  ]);
  assert.equal(contentWidth, 1008);
});

test("scroll layout creates a horizontal strip and zoom fills the workspace", () => {
  const s = computeLayout(tree, "scroll", false, 2, 1008, 600);
  assert.equal(s.placements.length, 3);
  assert.ok(s.contentWidth > 1008);
  assert.ok(s.placements[1].x > s.placements[0].x);
  assert.ok(s.placements.every((p) => p.y === 0 && p.height === 600));
  const z = computeLayout(tree, "scroll", true, 2, 1008, 600);
  assert.deepEqual(z.placements, [{ id: 2, x: 0, y: 0, width: 1008, height: 600 }]);
  assert.deepEqual(computeLayout(null, "tile", false, 0, 100, 100).placements, []);
});

test("web bounds are clipped and hidden for overlays or flipped panes", () => {
  const viewport = { x: 0, y: 80, width: 800, height: 500 };
  const slot = { x: 700, y: 100, width: 300, height: 200 };
  assert.deepEqual(webBounds(slot, viewport, {}, false), {
    bounds: { x: 700, y: 100, width: 100, height: 200 }, visible: true,
  });
  assert.equal(webBounds(slot, viewport, { show_shell: true }, false).visible, false);
  assert.equal(webBounds(slot, viewport, {}, true).visible, false);
  assert.equal(webBounds({ ...slot, x: 900 }, viewport, {}, false).visible, false);
});

test("URL validation accepts only web URLs", () => {
  assert.equal(normalizeWebUrl("localhost:3000"), "http://localhost:3000/");
  assert.equal(normalizeWebUrl("https://example.com/a"), "https://example.com/a");
  for (const bad of ["", "file:///etc/passwd", "javascript:alert(1)", "data:text/html,x",
    "tauri://localhost", "http://", "https://example.com/a b", "http://example.com\\@evil"]) {
    assert.equal(normalizeWebUrl(bad), null, bad);
  }
});

test("detects URLs and local ports in terminal output", () => {
  const found = detectUrls("\u001b[32mready\u001b[0m https://example.com/docs. listening on localhost:5173");
  assert.deepEqual(found, ["https://example.com/docs", "http://127.0.0.1:5173/"]);
  assert.deepEqual(mergeUrls(["file:///tmp/x", "http://localhost:1"], ["http://localhost:1/"]),
    ["http://localhost:1/"]);
});

test("terminal protocol preserves Unicode and escape sequences", () => {
  const text = "echo 'héllo 🌊' \\n\r\u001b[A";
  assert.equal(new TextDecoder().decode(decodeBase64(encodeText(text))), text);
  const writes: string[] = [];
  let resets = 0;
  const sink = {
    reset() { resets++; },
    write(d: Uint8Array | string) { writes.push(typeof d === "string" ? d : new TextDecoder().decode(d)); },
  };
  const cursor = applyOutput(sink, {
    pane: 1, data: encodeText("live"), cursor: 4, reset: true, exited: false, restored: "old\nline",
  });
  assert.equal(cursor, 4);
  assert.equal(resets, 1);
  assert.equal(writes[0], "old\r\nline");
  assert.equal(writes.at(-1), "live");
  applyOutput(sink, { pane: 1, data: encodeText("more"), cursor: 8, reset: false, exited: false });
  assert.equal(resets, 1);
});

test("collects paired shells and generates unique names", () => {
  const base = { title: "", agent: null, state: "idle" as const, urls: [], floating: false };
  const v: Pick<View, "panes"> = { panes: [
    { ...base, id: 1, kind: "shell" },
    { ...base, id: 2, kind: "web", shell: 3 },
    { ...base, id: 4, kind: "component" },
  ] };
  assert.deepEqual(terminalIds(v), [1, 3]);
  assert.equal(uniqueName("main", ["main", "main-2"]), "main-3");
});

test("keyboard shortcuts use physical keys and ignore other modifiers", () => {
  const e = { key: "w", code: "KeyW", altKey: true, ctrlKey: false, metaKey: false, shiftKey: false };
  assert.equal(shortcutFor(e), "flip");
  assert.equal(shortcutFor({ ...e, key: "∑" }), "flip");
  assert.equal(shortcutFor({ ...e, ctrlKey: true }), null);
  assert.equal(shortcutFor({ ...e, altKey: false }), null);
  assert.equal(shortcutFor({ ...e, code: "KeyN", shiftKey: true }), "shell-down");
});
