'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const root = path.join(__dirname, '..');
function fixture() {
  class Element {
    constructor(id) { this.id = id; this.hidden = false; this.disabled = false; this.attributes = {}; this.listeners = {}; this.dataset = {}; }
    setAttribute(key, value) { this.attributes[key] = value; }
    addEventListener(key, value) { this.listeners[key] = value; }
    focus() { this.focused = true; }
    click() { if (!this.disabled) this.listeners.click?.({}); }
  }
  const elements = new Map();
  const get = id => { if (!elements.has(id)) elements.set(id, new Element(id)); return elements.get(id); };
  const tabs = Array.from({length: 3}, (_, i) => get(`walk-tab-${i}`));
  const panels = Array.from({length: 3}, (_, i) => get(`walk-panel-${i}`));
  const gallery = Array.from({length: 6}, (_, i) => { const el = get(`slide-${i}`); el.dataset.slide = String(i); return el; });
  const document = {
    getElementById: get,
    querySelector: get,
    querySelectorAll: selector => ({'[data-walk]': tabs, '.walk-panel': panels, '[data-slide]': gallery}[selector] || [])
  };
  vm.runInNewContext(fs.readFileSync(path.join(root, 'website/app.js'), 'utf8'), {document});
  return {get, tabs, panels};
}
test('walkthrough controls select one step and respect start/end boundaries', () => {
  const {get, tabs, panels} = fixture();
  assert.equal(get('walk-count').textContent, 'Step 1 of 3');
  assert.equal(get('walk-back').disabled, true);
  get('walk-next').click();
  assert.deepEqual(panels.map(p => p.hidden), [true, false, true]);
  assert.equal(tabs[1].attributes['aria-selected'], 'true');
  assert.equal(tabs[1].focused, true);
  get('walk-next').click();
  assert.equal(get('walk-next').disabled, true);
  get('walk-back').click();
  assert.equal(get('walk-count').textContent, 'Step 2 of 3');
  tabs[0].click();
  assert.equal(panels[0].hidden, false);
});
test('keyboard tab controls support arrow wrapping, Home and End', () => {
  const {tabs, panels} = fixture();
  let prevented = false;
  tabs[0].listeners.keydown({key: 'ArrowLeft', preventDefault() { prevented = true; }});
  assert.equal(prevented, true);
  assert.equal(panels[2].hidden, false);
  tabs[2].listeners.keydown({key: 'Home', preventDefault() {}});
  assert.equal(panels[0].hidden, false);
  tabs[0].listeners.keydown({key: 'End', preventDefault() {}});
  assert.equal(panels[2].hidden, false);
  assert.deepEqual(tabs.map(t => t.tabIndex), [-1, -1, 0]);
});
test('static walkthrough remains readable without JavaScript and uses existing demo images', () => {
  const html = fs.readFileSync(path.join(root, 'website/index.html'), 'utf8');
  const panels = [...html.matchAll(/<article class="walk-panel"[^>]*>/g)];
  assert.equal(panels.length, 3);
  assert.ok(panels.every(([tag]) => !tag.includes('hidden')));
  assert.ok(html.includes('id="walkthrough"'));
  for (const [, image] of html.matchAll(/src="images\/([^"/]+)"/g)) {
    assert.ok(fs.existsSync(path.join(root, 'docs/images', image)));
  }
  const ids = [...html.matchAll(/\bid="([^"]+)"/g)].map(m => m[1]);
  assert.equal(new Set(ids).size, ids.length);
});
