import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

// 코바 세부 스위치 5개와 저속 학습 초기화: ControlMode=2일 때만 보이고,
// 스위치는 Params BOOL로 저장하며, 초기화는 KovaLaneCenteringLearned를 지운다.

function element(id) {
  return {
    id,
    dataset: {},
    value: "",
    checked: false,
    hidden: false,
    disabled: true,
    listeners: {},
    addEventListener(type, fn) {
      this.listeners[type] = fn;
    },
  };
}

function load({
  stored = "2",
  switches = {},
  fail = false,
  confirm = true,
  failRead = false,
} = {}) {
  const elements = new Map();
  const node = (id) => {
    if (!elements.has(id)) elements.set(id, element(id));
    return elements.get(id);
  };
  const select = node("controlModeSelect");
  const details = node("kovaControlDetails");
  details.hidden = true; // index.html ships it hidden
  const reset = node("kovaLearnedResetButton");
  reset.disabled = true;

  const calls = [];
  const removals = [];
  const toasts = [];
  const windowListeners = {};
  const window = {
    addEventListener(type, fn) {
      (windowListeners[type] ||= []).push(fn);
    },
    confirm: () => confirm,
  };

  const seen = [];
  const context = {
    window,
    document: { getElementById: (id) => node(id) },
    getUIText: (key, fallback) => fallback,
    showAppToast: (message, options) => toasts.push({ message, ...options }),
    appConfirm: async () => confirm,
    bulkGet: async (names) => {
      seen.push([...names]);
      if (failRead) throw new Error("read failed");
      return { ControlMode: stored, ...switches };
    },
    setParam: async (name, value, options) => {
      calls.push({ name, value, options });
      if (fail) throw new Error("boom");
      return { name, value };
    },
    removeParam: async (name, options) => {
      removals.push({ name, options });
      if (fail) throw new Error("boom");
      return true;
    },
  };
  context.globalThis = context;
  const source = readFileSync(
    new URL("../src/features/tools/control_mode.js", import.meta.url),
    "utf8",
  ).replace(/export \{[\s\S]*?\};/, "");
  vm.runInContext(source, vm.createContext(context));
  return {
    api: context.CarrotToolsControlMode,
    select,
    details,
    reset,
    node,
    calls,
    removals,
    toasts,
    seen,
    emit: (detail) => (windowListeners["carrot:paramchange"] || []).forEach((fn) => fn({ detail })),
  };
}

const SWITCH_IDS = [
  "kovaLaneCenteringSwitch",
  "kovaLowSpeedCenteringSwitch",
  "kovaCurveSlowdownSwitch",
  "kovaApproachSlowdownSwitch",
  "kovaLaunchProfileSwitch",
];

const tick = () => new Promise((resolve) => setImmediate(resolve));

test("ControlMode 1 hides the Kova details and 2 shows them", async () => {
  const rust = load({ stored: "1" });
  rust.api.init();
  await tick();
  assert.equal(rust.details.hidden, true);

  const kova = load({ stored: "2" });
  kova.api.init();
  await tick();
  assert.equal(kova.details.hidden, false);
  assert.equal(kova.select.value, "2");
  // The five switches and the reset button are usable in Kova mode.
  for (const id of SWITCH_IDS) assert.equal(kova.node(id).disabled, false, id);
  assert.equal(kova.reset.disabled, false);
});

test("choosing 코바 on the page shows the details immediately", async () => {
  const page = load({ stored: "1" });
  page.api.init();
  await tick();
  assert.equal(page.details.hidden, true);
  page.select.value = "2";
  await page.select.listeners.change();
  assert.equal(page.details.hidden, false);
  assert.equal(page.calls.at(-1).name, "ControlMode");
  assert.equal(page.calls.at(-1).value, "2");
});

test("a read failure says so and does not pretend to be 러스트", async () => {
  const page = load({ stored: "2", failRead: true });
  page.api.init();
  await tick();
  assert.equal(page.select.disabled, true);
  assert.equal(page.select.dataset.committedValue, "");
  assert.equal(page.details.hidden, true);
  assert.equal(page.toasts.at(-1).tone, "error");
  assert.match(page.toasts.at(-1).message, /읽지 못했/);
  for (const id of SWITCH_IDS) assert.equal(page.node(id).disabled, true, id);
});

test("the five switches show their stored value and save as Params 1/0", async () => {
  const page = load({
    switches: {
      KovaLaneCentering: "1",
      KovaLowSpeedCentering: "0",
      KovaCurveSlowdown: "1",
      KovaApproachSlowdown: "1",
      KovaLaunchProfile: "0",
    },
  });
  page.api.init();
  await tick();
  assert.deepEqual(page.seen[0], [
    "ControlMode",
    "KovaLaneCentering",
    "KovaLowSpeedCentering",
    "KovaCurveSlowdown",
    "KovaApproachSlowdown",
    "KovaLaunchProfile",
  ]);
  assert.equal(page.node("kovaLaneCenteringSwitch").checked, true);
  assert.equal(page.node("kovaLowSpeedCenteringSwitch").checked, false);
  assert.equal(page.node("kovaLaunchProfileSwitch").checked, false);

  // Turning one off writes "0", turning it back on writes "1".
  const curve = page.node("kovaCurveSlowdownSwitch");
  curve.checked = false;
  await curve.listeners.change();
  assert.equal(page.calls.at(-1).name, "KovaCurveSlowdown");
  assert.equal(page.calls.at(-1).value, "0");
  assert.equal(page.calls.at(-1).options.source, "web_ui");
  assert.equal(curve.dataset.committedValue, "0");
  assert.equal(page.toasts.at(-1).tone, "success");
  assert.match(page.toasts.at(-1).message, /다음 시동/);

  curve.checked = true;
  await curve.listeners.change();
  assert.equal(page.calls.at(-1).value, "1");
});

test("a failed switch save rolls the switch back", async () => {
  const page = load({ fail: true, switches: { KovaApproachSlowdown: "1" } });
  page.api.init();
  await tick();
  const approach = page.node("kovaApproachSlowdownSwitch");
  assert.equal(approach.checked, true);
  approach.checked = false;
  await approach.listeners.change();
  assert.equal(approach.checked, true);
  assert.equal(approach.disabled, false);
  assert.equal(page.toasts.at(-1).tone, "error");
});

test("저속 학습 초기화 asks first and then removes the learned entry", async () => {
  const cancelled = load({ confirm: false });
  cancelled.api.init();
  await tick();
  await cancelled.reset.listeners.click();
  assert.equal(cancelled.removals.length, 0);

  const page = load({ confirm: true });
  page.api.init();
  await tick();
  await page.reset.listeners.click();
  assert.equal(page.removals.length, 1);
  assert.equal(page.removals[0].name, "KovaLaneCenteringLearned");
  assert.equal(page.removals[0].options.source, "web_ui");
  assert.equal(page.toasts.at(-1).tone, "success");
  assert.match(page.toasts.at(-1).message, /지웠어요/);
  assert.equal(page.reset.disabled, false);
});

test("a carrot:paramchange from another screen updates the switches and the mode", async () => {
  const page = load();
  page.api.init();
  await tick();
  page.emit({ name: "KovaCurveSlowdown", value: "0" });
  assert.equal(page.node("kovaCurveSlowdownSwitch").checked, false);
  page.emit({ name: "KovaLaneCentering", value: "0" });
  assert.equal(page.node("kovaLaneCenteringSwitch").checked, false);
  page.emit({ name: "ControlMode", value: "1" });
  assert.equal(page.select.value, "1");
  assert.equal(page.details.hidden, true);
  page.emit({ name: "ControlMode", value: "2" });
  assert.equal(page.details.hidden, false);
});

test("the Tools page ships the five switches and the reset button inside the control group", () => {
  const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  assert.match(html, /id="kovaControlDetails"[^>]*hidden/);
  for (const [id, param] of [
    ["kovaLaneCenteringSwitch", "KovaLaneCentering"],
    ["kovaLowSpeedCenteringSwitch", "KovaLowSpeedCentering"],
    ["kovaCurveSlowdownSwitch", "KovaCurveSlowdown"],
    ["kovaApproachSlowdownSwitch", "KovaApproachSlowdown"],
    ["kovaLaunchProfileSwitch", "KovaLaunchProfile"],
  ]) {
    assert.match(html, new RegExp(`id="${id}"[^>]*data-kova-switch="${param}"`), id);
  }
  assert.match(html, /id="kovaLearnedResetButton"/);
  // All of it sits inside the 제어 방식 group, after the control mode select.
  const group = html.slice(html.indexOf('data-tools-group="control"'), html.indexOf('data-tools-group="git"'));
  assert.match(group, /id="controlModeSelect"/);
  assert.match(group, /id="kovaControlDetails"/);
  assert.match(group, /id="kovaLearnedResetButton"/);

  const bundle = readFileSync(new URL("../js/generated/tools.js", import.meta.url), "utf8");
  assert.match(bundle, /KovaLaneCentering/);
  assert.match(bundle, /KovaLaunchProfile/);
});
