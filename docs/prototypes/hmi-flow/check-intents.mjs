import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { test } from "node:test";

const require = createRequire(new URL("../../../apps/web/package.json", import.meta.url));
const { JSDOM } = require("jsdom");
const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8");

function open(t, size) {
  const dom = new JSDOM(read("index.html"), { runScripts: "outside-only" });
  const { window } = dom;
  t.after(() => window.close());
  window.ResizeObserver = class { observe() {} };
  window.HTMLElement.prototype.scrollIntoView = () => {};
  const scripts = Array.from(window.document.querySelectorAll("script[src]"), (script) => read(script.getAttribute("src")));
  window.eval(scripts.join("\n"));
  const find = (s) => window.document.querySelector(s);
  const action = (key) => find('[data-intent="' + key + '"]');
  const snapshot = () => JSON.parse(JSON.stringify(window.prototypeSnapshot()));
  const actions = () => snapshot().requests.map((r) => r.body.command.action);
  const draft = (field, value) => {
    const input = find("#draft-" + field);
    input.value = value;
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
  };
  const resize = (width) => find('[data-size="' + width + '"]').click();
  const reflow = () => { resize("800x480"); resize("480x600"); };
  const confirm = () => {
    draft("speed", "15.375");
    action("check").click();
    action("commit").click();
    if (size === "open-then-reflow") reflow();
    assert.ok(snapshot().pending);
  };
  resize(size === "open-then-reflow" ? "full" : size);
  return { window, find, action, snapshot, actions, draft, reflow, confirm };
}

// jsdom dispatches events; model only the Enter-to-click default action here.
// A fresh keydown after release is a separate operator gesture.
function enter(ui, repeat) {
  const target = ui.window.document.activeElement;
  const event = new ui.window.KeyboardEvent("keydown", {
    key: "Enter", repeat, bubbles: true, cancelable: true,
  });
  if (target.dispatchEvent(event) && target.matches("button:enabled")) target.click();
}

for (const size of ["full", "800x480", "480x600", "open-then-reflow"]) {
  for (const gesture of ["short", "held", "double-click", "cancel"]) {
    test(size + " / " + gesture, (t) => {
      const ui = open(t, size);
      ui.confirm();
      const check = ui.snapshot().checked;
      if (gesture === "cancel") {
        ui.find("#cancel").focus();
        enter(ui, false);
        enter(ui, true);
        assert.deepEqual(ui.actions(), ["check"]);
        assert.equal(ui.snapshot().pending, null);
        return;
      }
      const approve = ui.find("#approve");
      if (gesture === "double-click") {
        approve.click();
        ui.action("start").dispatchEvent(new ui.window.MouseEvent("click", { detail: 2, bubbles: true }));
      } else {
        approve.focus();
        enter(ui, false);
        if (gesture === "held") enter(ui, true);
      }
      assert.deepEqual(ui.actions(), ["check", "commit"]);
      assert.equal(ui.snapshot().requests[1].body.command.check_id, check.check_id);
      assert.equal(ui.window.document.activeElement.id, "operation-status");
      ui.action("start").focus();
      enter(ui, false);
      assert.deepEqual(ui.actions(), ["check", "commit", "start"]);
      assert.equal(ui.snapshot().requests[2].body.command.accepted_version, ui.snapshot().acceptance.version);
    });
  }
  for (const from of ["idle", "pending"]) {
    test(size + " / unconfirmed Stop from " + from, (t) => {
      const ui = open(t, size);
      if (from === "pending") ui.confirm();
      const previousRequests = ui.actions();
      ui.action("stop").click();
      ui.draft("ramp", "0.41");
      ui.reflow();
      ui.find('[data-sample="stop_confirmed"]').click();
      assert.equal(ui.snapshot().stopRequired, true);
      assert.equal(ui.snapshot().pending, null);
      assert.equal(ui.snapshot().draft.ramp, "0.41");
      assert.match(ui.find("#operation-status").textContent, /停止未确认/);
      assert.equal(ui.find(".operation-feedback").dataset.warn, "true");
      for (const intent of ["check", "commit", "start"]) {
        assert.equal(ui.action(intent).disabled, true);
        ui.action(intent).click();
      }
      assert.deepEqual(ui.actions(), [...previousRequests, "stop"]);
    });
  }
}
