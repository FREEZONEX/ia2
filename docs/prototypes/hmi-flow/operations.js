"use strict";

const operationButtons = {};
host.addEventListener("keydown", (event) => {
  if (event.repeat && (event.key === "Enter" || event.key === " ") &&
      event.target.closest("[data-intent], #approve, #cancel")) {
    event.preventDefault();
  }
});
for (const button of document.querySelectorAll("[data-intent]")) {
  const intent = button.dataset.intent;
  bindNode(button, operationId);
  button.querySelector("[data-intent-label]").textContent = operation.action[intent].label;
  operationButtons[intent] = button;
  button.addEventListener("click", (event) => {
    if (intent === "stop" || event.detail <= 1) requestIntent(intent);
  });
}
byId("operation-subtitle").textContent = "模拟轴 A / B · 当前草稿";
for (const field of fields) {
  const wrapper = make("div", "parameter");
  const label = make("label", "", operation.fieldLabels[field.id] ?? field.label);
  const input = bindNode(make("input"), operationId);
  const unit = make("small", "", field.unit);
  input.id = "draft-" + field.id;
  unit.id = "unit-" + field.id;
  label.htmlFor = input.id;
  input.type = "text";
  input.inputMode = "decimal";
  input.autocomplete = "off";
  input.maxLength = 16;
  input.value = demo.draft[field.id];
  input.dataset.field = field.id;
  input.setAttribute("aria-describedby", unit.id);
  input.addEventListener("input", () => {
    demo.draft[field.id] = input.value;
    demo.epoch++;
    demo.checked = null;
    updateOperation("草稿已修改", "检查参数后可提交。");
  });
  const box = make("div", "parameter-value");
  box.append(input, unit);
  wrapper.append(label, box);
  $(".operation-fields").append(wrapper);
}

function checkedForCurrentDraft() {
  return demo.checked && demo.checked.check_epoch === demo.epoch &&
    demo.checked.based_on_version === (demo.accepted?.version ?? 0) &&
    Date.now() < demo.checked.deadline && !demo.checked.commit_block;
}

function updateOperation(title, detail, warning = false) {
  if (demo.stopRequired) {
    title = "演练回执 · 停止未确认";
    detail = "缺少合格的停止反馈。提交和启动已锁定。";
    warning = true;
  }
  byId("operation-status").textContent = title;
  byId("operation-detail").textContent = detail;
  $(".operation-feedback").dataset.warn = warning;
  operationButtons.check.disabled = demo.stopRequired;
  operationButtons.commit.disabled = demo.stopRequired || !checkedForCurrentDraft();
  operationButtons.start.disabled = demo.stopRequired || !demo.armed;
}
updateOperation("草稿待检查", "操作命令写入本页请求记录。");

function logRequest({ node, transport, method, path, body, status, response }) {
  const record = { sequence: demo.requests.length + 1, time: clock(), node, transport, method, path, body, status, response };
  demo.requests.push(record);
  byId("request-empty").hidden = true;
  byId("request-count").textContent = demo.requests.length;
  const item = make("li");
  const details = make("details");
  const action = body.command?.action ?? body.action;
  details.append(make("summary", "", method + " " + action + " · " + status), make("pre", "", JSON.stringify(record, null, 2)));
  item.append(details);
  byId("requests").append(item);
}

function localPost(command, status, response) {
  logRequest({
    node: operationId, transport: "operation-v1-in-memory", method: "POST", path: apiPath,
    body: { target: { ...target }, command }, status, response,
  });
}

function encodedParameters() {
  const encoded = {};
  for (const field of fields) {
    const value = demo.draft[field.id].trim();
    const parts = /^(\d+)(?:\.(\d+))?$/.exec(value);
    const scale = String(field.counts_per_unit).length - 1;
    const fraction = parts?.[2]?.replace(/0+$/, "") ?? "";
    const name = operation.fieldLabels[field.id];
    if (!parts || fraction.length > scale) throw new Error(name + "需要可按夹具分辨率编码的十进制数值");
    const counts = Number(parts[1]) * field.counts_per_unit + Number(fraction.padEnd(scale, "0"));
    if (!Number.isSafeInteger(counts) || counts < field.min_encoded || counts > field.max_encoded) {
      throw new Error(name + "超出夹具范围");
    }
    encoded[field.id] = counts;
  }
  if (encoded.ramp * 1000 < encoded.speed) throw new Error("此转速需要更长的加速斜坡");
  if (encoded.ramp + encoded.hold > 250) throw new Error("加速斜坡与保持时间合计需在 2.50 s 内");
  return { encoded, values: { ...demo.draft } };
}

function checkParameters() {
  const command = { action: "check", lease, values: { ...demo.draft } };
  let parameters;
  try {
    parameters = encodedParameters();
  } catch (error) {
    demo.checked = null;
    localPost(command, 422, { message: error.message });
    updateOperation("参数检查失败", error.message, true);
    return;
  }
  const check = {
    target: { ...target }, check_id: uuid(), based_on_version: demo.accepted?.version ?? 0,
    checked_scan: 1, check_epoch: demo.epoch, expires_in_ms: 30000, parameters,
    commit_block: parameters.encoded.speed > 80000 ? "转速超出演练夹具写入策略" : null,
  };
  demo.checked = { ...check, deadline: Date.now() + check.expires_in_ms };
  setTimeout(() => {
    if (demo.checked?.check_id !== check.check_id) return;
    demo.checked = null;
    if (demo.pending) closeConfirmation("invalidated");
    updateOperation("参数检查已过期", "草稿已保留，请重新检查。", true);
  }, check.expires_in_ms);
  localPost(command, 200, check);
  updateOperation(
    check.commit_block ? "检查通过 · 提交受限" : "检查通过 · 等待提交",
    check.commit_block ?? "校验的草稿可用于本次提交。", Boolean(check.commit_block),
  );
}

function requestIntent(intent) {
  if (intent === "stop") {
    if (demo.pending) closeConfirmation("stopped");
    const operation_id = uuid();
    localPost({ action: "stop", operation_id }, 200, { operation_id, kind: "stop", status: "stop_unconfirmed", observed_scan: null });
    demo.stopRequired = true;
    demo.checked = null;
    demo.armed = false;
    updateOperation();
    $(".operation-feedback").scrollIntoView({ block: "nearest" });
    operationButtons.stop.focus({ preventScroll: true });
    return;
  }
  if (demo.stopRequired) return;
  if (intent === "check") {
    checkParameters();
    return;
  }
  if (intent === "start" && demo.armed) {
    const operation_id = uuid();
    localPost({ action: "start", lease, operation_id, accepted_version: demo.accepted.version }, 200, {
      operation_id, kind: "start", status: "completed", parameter_version: demo.accepted.version,
    });
    demo.armed = false;
    demo.checked = null;
    updateOperation("演练回执 · 循环完成", "同一参数版本的启动资格已使用。");
    return;
  }
  if (intent === "commit" && operation.action[intent].confirm && checkedForCurrentDraft()) {
    openConfirmation(intent);
  }
}

function openConfirmation(intent) {
  if (demo.pending) return;
  const pending = {
    screen: screen.screen, project: screen.project, node: operationId, action: intent,
    target: { ...target }, checkId: demo.checked.check_id, epoch: demo.epoch, draft: { ...demo.draft },
  };
  demo.pending = Object.freeze(pending);
  byId("confirmation-facts").replaceChildren(...facts([
    ["工程 / 操作组", pending.target.project + " / " + pending.target.group, true],
    ["节点", pending.node, true],
    ["演练实例", pending.target.instance, true],
  ]));
  byId("confirmation-values").replaceChildren(...fields.map((field) => {
    const reading = metric(field.id + "-confirm", operation.fieldLabels[field.id], field.unit);
    reading.number.textContent = pending.draft[field.id];
    return reading.wrapper;
  }));
  cover.hidden = false;
  scroller.inert = true;
  topNav.inert = true;
  byId("cancel").focus({ preventScroll: true });
}

function closeConfirmation(outcome) {
  if (!demo.pending) return;
  demo.lastConfirmation = { ...demo.pending, outcome };
  demo.pending = null;
  cover.hidden = true;
  scroller.inert = false;
  topNav.inert = false;
  const returnTarget = outcome === "cancelled" ? operationButtons.commit : byId("operation-status");
  returnTarget.focus({ preventScroll: true });
}

byId("cancel").addEventListener("click", () => closeConfirmation("cancelled"));
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && demo.pending) {
    event.preventDefault();
    closeConfirmation("cancelled");
  }
});
byId("approve").addEventListener("click", () => {
  const pending = demo.pending;
  if (!pending) return;
  if (!checkedForCurrentDraft() || pending.checkId !== demo.checked.check_id || pending.epoch !== demo.epoch ||
      JSON.stringify(pending.target) !== JSON.stringify(target) || JSON.stringify(pending.draft) !== JSON.stringify(demo.draft)) {
    closeConfirmation("invalidated");
    updateOperation("确认已失效", "请重新检查当前草稿。", true);
    return;
  }
  const operation_id = uuid();
  const version = (demo.accepted?.version ?? 0) + 1;
  const parameters = demo.checked.parameters;
  closeConfirmation("submitted");
  localPost({ action: pending.action, lease, check_id: pending.checkId, operation_id }, 200, {
    operation_id, kind: "commit", status: "accepted", parameter_version: version, parameters,
  });
  demo.accepted = { version, parameters };
  demo.checked = null;
  demo.armed = true;
  updateOperation("演练回执 · 参数已接受", "版本 v" + version + "。可独立启动循环。");
});
