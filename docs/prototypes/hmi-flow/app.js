"use strict";

const $ = (selector) => document.querySelector(selector);
const byId = (id) => document.getElementById(id);
const make = (tag, className, content) => {
  const element = document.createElement(tag);
  if (className) element.className = className;
  if (content !== undefined) element.textContent = content;
  return element;
};
const copy = (value) => JSON.parse(JSON.stringify(value));
const clock = () => new Date(Date.now() + 8 * 3600 * 1000).toISOString().replace("Z", "+08:00");
function uuid() {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join("-");
}

const { screen, archive } = flowPrototypeFixture;
const operationId = "cycle_operation";
const operation = screen.nodes[operationId];
const processNode = screen.nodes.cycle_process;
const trend = screen.nodes.cycle_trend;
const fields = archive.view.fields;
const params = new URLSearchParams(location.search);
const host = byId("hmi-host");
const scroller = $(".scroller");
const topNav = $(".top-nav");
const cover = $(".confirmation-cover");
const apiPath = "/api/runtime/operations/" + encodeURIComponent(operation.group);
const target = Object.freeze({ ...archive.view.target, instance: uuid() });
const lease = uuid();
const demo = {
  draft: { ...operation.draft },
  checked: null,
  epoch: 0,
  accepted: null,
  armed: false,
  stopRequired: false,
  pending: null,
  lastConfirmation: null,
  requests: [],
  pilotOn: false,
  receipt: archive.samples[0].sample,
  trendWindow: 60,
  trendIndex: trend.series[0].values.length - 1,
};

function bindNode(element, id) {
  element.dataset.nodeId = id;
  return element;
}

function goTo(id) {
  const region = byId(id);
  const heading = region.querySelector("h2, h3");
  heading.focus({ preventScroll: true });
  region.scrollIntoView({ block: "start" });
}

function facts(items) {
  return items.map(([label, value, code]) => {
    const group = make("div");
    const output = make("dd");
    if (code) output.append(make("code", "", value ?? "—"));
    else output.textContent = value ?? "—";
    group.append(make("dt", "", label), output);
    return group;
  });
}

function metric(id, label, unit) {
  const wrapper = bindNode(make("dl", "reading"), id);
  const number = make("span", "", "—");
  const dd = make("dd");
  dd.append(number);
  if (unit) dd.append(make("small", "", unit));
  wrapper.append(make("dt", "", label), dd);
  return { wrapper, number };
}

if (params.get("theme") === "light") document.documentElement.dataset.theme = "light";
byId("context").textContent = screen.project + " / " + screen.screen;
byId("screen-title").textContent = screen.title;
byId("source-commit").textContent = archive.head.slice(0, 12);
byId("api-version").textContent = archive.view.api_version;
host.dataset.screen = screen.screen;

const dashboard = $(".dashboard");
const regions = screen.layout.order.map((id) => {
  const section = bindNode(dashboard.querySelector('[data-region="' + id + '"]'), id);
  section.id = id;
  section.querySelector("h2").textContent = screen.nodes[id].label;
  return section;
});
dashboard.append(...regions);

for (const nav of screen.navigation) {
  const anchor = bindNode(make("a", "control", nav.label), nav.id);
  anchor.href = "#" + nav.target;
  if (nav.target === operationId) anchor.setAttribute("aria-current", "location");
  anchor.addEventListener("click", (event) => {
    event.preventDefault();
    topNav.querySelector("[aria-current]")?.removeAttribute("aria-current");
    anchor.setAttribute("aria-current", "location");
    goTo(nav.target);
  });
  topNav.append(anchor);
}
bindNode($(".alarm-summary"), screen.alarms.id);
byId("alarm-count").textContent = screen.alarms.items.length;
byId("alarm-title").textContent = screen.alarms.items[0].label;
byId("open-alarms").addEventListener("click", (event) => {
  event.preventDefault();
  goTo("alarm-detail");
});
for (const alarm of screen.alarms.items) {
  const row = make("li");
  const label = make("span", "", alarm.label);
  label.append(make("code", "", alarm.id));
  row.append(make("strong", "", alarm.severity), label);
  $("#alarm-detail ul").append(row);
}

const receiptLabels = {
  accepted: ["参数已接受", "回响版本与全部编码字段一致。"],
  completed: ["循环完成", "PLC 观测到匹配启动的完成阶段。"],
  protected: ["保护停止", "PLC 报告保护停止。"],
  stop_unconfirmed: ["停止未确认", "截止前未取得匹配序号和合格停止反馈。"],
  stop_confirmed: ["停止已确认", "匹配的停止序号和合格反馈均已观测。"],
  recovered: ["查回完成回执", "原响应丢失后，按原 UUID 读取既有回执。"],
  interrupted: ["操作员停止", "PLC 报告由操作员停止对应循环。"],
  explicit_stop: ["运行中停止已确认", "CLI 的停止请求取得匹配序号和合格反馈。"],
};
const readingNodes = screen.nodes.cycle_readback.children.map((node) => {
  const reading = metric(node.id, node.label, node.unit);
  reading.wrapper.dataset.binding = node.bind.value;
  $(".readings").append(reading.wrapper);
  return { ...node, element: reading.number };
});
const receiptButtons = new Map();
for (const receipt of archive.samples) {
  const button = make("button", "control secondary");
  button.type = "button";
  button.dataset.sample = receipt.sample;
  button.append(make("span", "", receiptLabels[receipt.sample][0]), make("code", "", receipt.sample));
  button.addEventListener("click", () => selectReceipt(receipt));
  $(".receipt-list").append(button);
  receiptButtons.set(receipt.sample, button);
}

function selectReceipt(receipt) {
  demo.receipt = receipt.sample;
  for (const [sample, button] of receiptButtons) button.setAttribute("aria-pressed", String(sample === receipt.sample));
  const [label, summary] = receiptLabels[receipt.sample];
  const warns = ["protection_stopped", "operator_stopped", "stop_unconfirmed"].includes(receipt.status);
  $("#readback-state strong").textContent = label;
  byId("readback-state").dataset.warn = warns;
  for (const node of readingNodes) {
    const raw = node.bind.value.split(".").reduce((value, key) => value?.[key], receipt);
    const divisor = fields.find((field) => field.id === node.countsPerUnit)?.counts_per_unit ?? 1;
    node.element.textContent = raw == null ? "—" : raw / divisor;
  }
  $(".receipt-details").dataset.warn = warns;
  byId("receipt-status").textContent = label;
  byId("receipt-summary").textContent = summary;
  byId("receipt-fields").replaceChildren(...facts([
    ["回执状态", receipt.status, true],
    ["操作 UUID", receipt.operation_id, true],
    ["历史实例", receipt.target.instance, true],
    ["来源", receipt.origin + (receipt.owner ? " / " + receipt.owner : "")],
    ["发出 / 观测扫描", (receipt.issued_scan ?? "—") + " / " + (receipt.observed_scan ?? "—"), true],
    ["Stop 序号 / 回读", (receipt.stop_sequence ?? "—") + " / " + (receipt.plc_readback?.stop_seen ?? "—"), true],
    ["原始观测", "JSONL 第 " + receipt.evidence.cli_final_receipt.line + " 行 · " + receipt.evidence.cli_final_receipt.time, true],
  ]));
  byId("receipt-json").textContent = JSON.stringify(receipt, null, 2);
}
selectReceipt(archive.samples[0]);

const viewport = $(".diagram-viewport");
const diagram = $(".diagram-world");
const track = $(".diagram-track");
const spatial = processNode.grid;
diagram.style.width = spatial.w + "px";
diagram.style.height = spatial.h + "px";
for (const node of processNode.children) {
  let element;
  if (node.type === "button") {
    element = make("button", "control pilot", node.label);
    element.type = "button";
    element.dataset.binding = node.bind.on.variable;
    element.addEventListener("click", () => {
      const action = node.action.tap;
      const value = !demo.pilotOn;
      logRequest({
        node: node.id, transport: "fixture-host", method: "LOCAL", path: "writeVariable",
        body: { action: action.kind, variable: action.variable, typeName: "BOOL", value },
        status: 200, response: { value, source: "mock readback" },
      });
      demo.pilotOn = value;
      renderPilot();
    });
  } else if (node.type === "symbol") {
    element = make("div", "axis");
    element.append(make("span", "axis-icon", node.id.endsWith("a") ? "A" : "B"), make("strong", "", node.label));
    element.firstChild.setAttribute("aria-hidden", "true");
  } else if (node.type === "text") {
    element = make("span", "diagram-label", node.label);
  } else {
    element = make("span", node.variant);
    element.setAttribute("aria-hidden", "true");
  }
  bindNode(element, node.id);
  Object.assign(element.style, { left: node.x + "px", top: node.y + "px", width: node.w + "px", height: node.h + "px" });
  diagram.append(element);
}

function renderPilot() {
  const pilot = diagram.querySelector("button");
  pilot.setAttribute("aria-pressed", String(demo.pilotOn));
  $(".diagram-meta").dataset.on = demo.pilotOn;
  byId("pilot-state").textContent = demo.pilotOn ? "演练反馈 · 指示灯亮" : "演练反馈 · 指示灯灭";
}
renderPilot();

function fitDiagram() {
  const scale = Math.max(spatial.minScale, Math.min(1, viewport.clientWidth / spatial.w));
  diagram.dataset.scale = scale;
  diagram.style.transform = "scale(" + scale + ")";
  track.style.width = Math.floor(spatial.w * scale) + "px";
  track.style.height = Math.ceil(spatial.h * scale) + "px";
  $(".pan-controls").hidden = track.offsetWidth <= viewport.clientWidth;
}
new ResizeObserver(fitDiagram).observe(viewport);
fitDiagram();
for (const button of document.querySelectorAll("[data-pan]")) {
  button.addEventListener("click", () => viewport.scrollBy({ left: Number(button.dataset.pan) * viewport.clientWidth * .6 }));
}

const canvas = $("canvas");
const chart = $(".chart");
const slider = byId("trend-index");
const lastIndex = trend.series[0].values.length - 1;
for (const series of trend.series) {
  const item = make("span", "", series.label);
  item.dataset.binding = series.bind;
  item.prepend(make("i", series.style));
  byId("trend-legend").append(item);
}

function drawTrend() {
  const width = canvas.clientWidth;
  const height = canvas.clientHeight;
  if (!width || !height) return;
  const density = devicePixelRatio || 1;
  canvas.width = Math.round(width * density);
  canvas.height = Math.round(height * density);
  const ctx = canvas.getContext("2d");
  ctx.scale(density, density);
  const theme = getComputedStyle(document.documentElement);
  const color = (name) => theme.getPropertyValue("--" + name).trim();
  const left = 34, top = 15, right = width - 12, bottom = height - 24;
  const first = Number(slider.min);
  const x = (index) => left + (right - left) * (index - first) / (lastIndex - first);
  const y = (value) => bottom - (bottom - top) * value / 20;
  ctx.font = "10px " + color("mono");
  ctx.strokeStyle = color("soft-line");
  ctx.fillStyle = color("muted");
  ctx.lineWidth = 1;
  for (const tick of [0, 5, 10, 15, 20]) {
    ctx.beginPath();
    ctx.moveTo(left, y(tick) + .5);
    ctx.lineTo(right, y(tick) + .5);
    ctx.stroke();
    ctx.fillText(String(tick), 8, y(tick) + 3);
  }
  ctx.textAlign = "center";
  for (let index = first; index <= lastIndex; index += (lastIndex - first) / 2) {
    ctx.fillText(index === lastIndex ? "0 s" : "−" + (lastIndex - index) * trend.stepSeconds + " s", x(index) - (index === lastIndex ? 3 : 0), height - 7);
  }
  function trace(values) {
    for (let i = first; i <= lastIndex; i++) {
      if (i === first) ctx.moveTo(x(i), y(values[i]));
      else ctx.lineTo(x(i), y(values[i]));
    }
  }
  const feedback = trend.series.find((series) => series.style === "feedback");
  ctx.beginPath();
  trace(feedback.values);
  ctx.lineTo(right, bottom);
  ctx.lineTo(left, bottom);
  ctx.closePath();
  ctx.fillStyle = color("chart-fill");
  ctx.fill();
  for (const series of trend.series) {
    ctx.beginPath();
    trace(series.values);
    ctx.setLineDash(series.style === "setpoint" ? [5, 4] : []);
    ctx.lineWidth = series.style === "setpoint" ? 1.3 : 2;
    ctx.strokeStyle = color(series.style === "setpoint" ? "chart-setpoint" : "accent");
    ctx.stroke();
  }
  const cursorX = x(demo.trendIndex);
  const cursorY = y(feedback.values[demo.trendIndex]);
  ctx.beginPath();
  ctx.moveTo(cursorX, top);
  ctx.lineTo(cursorX, bottom);
  ctx.strokeStyle = color("muted");
  ctx.lineWidth = 1;
  ctx.stroke();
  ctx.beginPath();
  ctx.arc(cursorX, cursorY, 4, 0, Math.PI * 2);
  ctx.fillStyle = color("accent");
  ctx.fill();
}

function setTrendIndex(index) {
  demo.trendIndex = Math.max(Number(slider.min), Math.min(lastIndex, index));
  slider.value = demo.trendIndex;
  const stamp = (demo.trendIndex - lastIndex) * trend.stepSeconds;
  const values = trend.series.map((series) => series.values[demo.trendIndex].toFixed(1));
  const description = stamp + " s · 设定 " + values[0] + " / 反馈 " + values[1] + " rpm";
  byId("trend-position").textContent = description;
  slider.setAttribute("aria-valuetext", description);
  drawTrend();
}

function setTrendWindow(seconds) {
  demo.trendWindow = seconds;
  slider.min = lastIndex - seconds / trend.stepSeconds;
  slider.max = lastIndex;
  for (const button of document.querySelectorAll("[data-window]")) {
    button.setAttribute("aria-pressed", String(Number(button.dataset.window) === seconds));
  }
  setTrendIndex(demo.trendIndex);
}

for (const button of document.querySelectorAll("[data-window]")) {
  button.addEventListener("click", () => setTrendWindow(Number(button.dataset.window)));
}
slider.addEventListener("input", () => setTrendIndex(Number(slider.value)));
let touchdown = null;
chart.addEventListener("pointerdown", (event) => { touchdown = { x: event.clientX, y: event.clientY }; });
chart.addEventListener("pointercancel", () => { touchdown = null; });
chart.addEventListener("pointerup", (event) => {
  const start = touchdown;
  touchdown = null;
  if (!start || Math.hypot(start.x - event.clientX, start.y - event.clientY) > 8) return;
  const box = chart.getBoundingClientRect();
  const ratio = Math.max(0, Math.min(1, (event.clientX - box.x - 34) / (box.width - 46)));
  const first = Number(slider.min);
  setTrendIndex(first + Math.round((lastIndex - first) * ratio));
});
new ResizeObserver(drawTrend).observe(chart);
setTrendWindow(60);

if (!params.has("panel")) {
  document.body.classList.add("preview-active");
  byId("preview-tools").hidden = false;
  const updateSize = () => {
    byId("preview-size").textContent = host.clientWidth + " × " + host.clientHeight +
      " 容器 / " + innerWidth + " × " + innerHeight + " 页面";
  };
  const selectSize = (size) => {
    const [width, height] = size.split("x");
    host.style.setProperty("--preview-w", size === "full" ? "100%" : width + "px");
    host.style.setProperty("--preview-h", size === "full" ? "100%" : height + "px");
    for (const button of document.querySelectorAll("[data-size]")) {
      button.setAttribute("aria-pressed", String(button.dataset.size === size));
    }
  };
  for (const button of document.querySelectorAll("[data-size]")) {
    button.addEventListener("click", () => selectSize(button.dataset.size));
  }
  new ResizeObserver(updateSize).observe(host);
  selectSize("full");
}

Object.defineProperty(window, "prototypeSnapshot", {
  value: () => copy({
    document: { project: screen.project, screen: screen.screen, order: screen.layout.order },
    target, draft: demo.draft, checked: demo.checked, pending: demo.pending, lastConfirmation: demo.lastConfirmation,
    requests: demo.requests, acceptance: demo.accepted, armed: demo.armed, stopRequired: demo.stopRequired,
    pilotOn: demo.pilotOn, archiveSample: demo.receipt, archiveTarget: archive.view.target,
    trend: { window: demo.trendWindow, index: demo.trendIndex },
  }),
});
