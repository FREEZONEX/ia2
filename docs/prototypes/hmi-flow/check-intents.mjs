import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";

const require = createRequire(new URL("../../../apps/web/package.json", import.meta.url));
const { webkit } = require("playwright-core");

async function open(t) {
  const browser = await webkit.launch();
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1366, height: 768 } });
  const network = [];
  page.on("request", (request) => {
    if (/^https?:/.test(request.url())) network.push(request.url());
  });
  await page.goto(new URL("index.html", import.meta.url).href);
  assert.equal(await page.locator("#preview-tools").isVisible(), true, "local scripts must initialize the page");
  t.after(() => assert.deepEqual(network, []));
  const action = (name) => page.locator('[data-intent="' + name + '"]');
  const snapshot = () => page.evaluate(() => window.prototypeSnapshot());
  async function resize(width, height) {
    await page.locator('[data-size="' + width + "x" + height + '"]').click();
    const box = await page.locator("#hmi-host").boundingBox();
    assert.deepEqual([box.width, box.height], [width, height]);
  }
  return { page, action, snapshot, resize };
}

async function heldEnter(page) {
  await page.keyboard.down("Enter");
  await page.keyboard.down("Enter");
  await page.keyboard.up("Enter");
}

test("open the local file, resize during confirmation, then commit and start separately", async (t) => {
  const { page, action, snapshot, resize } = await open(t);
  await page.locator("#draft-speed").fill("15.375");
  await action("check").click();
  const { checked } = await snapshot();
  await action("commit").click();
  await resize(800, 480);
  await resize(480, 600);
  assert.equal((await snapshot()).pending.draft.speed, "15.375");

  await page.locator("#cancel").focus();
  await heldEnter(page);
  const cancelled = await snapshot();
  assert.equal(cancelled.pending, null);
  assert.deepEqual(cancelled.requests.map((r) => r.body.command.action), ["check"]);

  await action("commit").click();
  await page.locator("#approve").focus();
  await heldEnter(page);
  const submitted = await snapshot();
  assert.deepEqual(submitted.requests.map((r) => r.body.command.action), ["check", "commit"]);
  assert.equal(submitted.requests[1].body.command.check_id, checked.check_id);
  assert.equal(await page.locator("#operation-status").evaluate((el) => el === document.activeElement), true);

  await action("start").dblclick();
  const started = await snapshot();
  assert.deepEqual(started.requests.map((r) => r.body.command.action), ["check", "commit", "start"]);
  assert.equal(started.requests[2].body.command.accepted_version, submitted.acceptance.version);
});

test("an unconfirmed Stop stays visible and inhibits commands after reflow", async (t) => {
  const { page, action, snapshot, resize } = await open(t);
  await action("check").click();
  await action("commit").click();
  await action("stop").click();
  await page.locator("#draft-ramp").fill("0.41");
  await resize(480, 600);
  await page.locator('[data-sample="stop_confirmed"]').click();
  const stopped = await snapshot();
  assert.equal(stopped.pending, null);
  assert.equal(stopped.stopRequired, true);
  assert.equal(stopped.draft.ramp, "0.41");
  assert.match(await page.locator("#operation-status").textContent(), /停止未确认/);
  for (const name of ["check", "commit", "start"]) assert.equal(await action(name).isDisabled(), true);
  assert.deepEqual(stopped.requests.map((r) => r.body.command.action), ["check", "stop"]);
});
