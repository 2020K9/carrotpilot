import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

function load({ stored = "1", fail = false } = {}) {
  const select = {
    dataset: {},
    value: "",
    disabled: true,
    listeners: {},
    addEventListener(type, fn) {
      this.listeners[type] = fn;
    },
  };
  const calls = [];
  const toasts = [];
  const context = {
    document: { getElementById: (id) => (id === "controlModeSelect" ? select : null) },
    getUIText: (key, fallback) => fallback,
    showAppToast: (message, options) => toasts.push({ message, ...options }),
    bulkGet: async (names) => {
      // ControlMode first, then the five Kova switches.
      assert.deepEqual([...names].slice(0, 1), ["ControlMode"]);
      return { ControlMode: stored };
    },
    setParam: async (name, value, options) => {
      calls.push({ name, value, options });
      if (fail) throw new Error("boom");
      return { name, value };
    },
  };
  context.globalThis = context;
  const source = readFileSync(
    new URL("../src/features/tools/control_mode.js", import.meta.url),
    "utf8",
  ).replace(/export \{[\s\S]*?\};/, "");
  vm.runInContext(source, vm.createContext(context));
  return { api: context.CarrotToolsControlMode, select, calls, toasts };
}

test("the tools page control mode select shows the stored controller and saves a change", async () => {
  const { api, select, calls, toasts } = load({ stored: "2" });
  api.init();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(select.value, "2");
  assert.equal(select.disabled, false);
  assert.equal(select.dataset.committedValue, "2");

  select.value = "1";
  await select.listeners.change();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].name, "ControlMode");
  assert.equal(calls[0].value, "1");
  assert.equal(calls[0].options.source, "web_ui");
  assert.equal(select.dataset.committedValue, "1");
  assert.equal(toasts.at(-1).tone, "success");
  assert.match(toasts.at(-1).message, /바로 반영/);

  // choosing the same value again does not write anything
  await select.listeners.change();
  assert.equal(calls.length, 1);
});

test("a broken stored value reads as the Rust default and a failed save rolls back", async () => {
  const { api, select, toasts } = load({ stored: "bogus", fail: true });
  api.init();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(select.value, "1");
  select.value = "2";
  await select.listeners.change();
  assert.equal(select.value, "1");
  assert.equal(toasts.at(-1).tone, "error");
  assert.equal(select.disabled, false);
});

test("the Tools page has the control mode group with its two Korean options", () => {
  const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  assert.match(html, /data-tools-group="control"/);
  assert.match(html, /id="controlModeSelect"/);
  assert.match(html, /<option id="controlModeOptionRust" value="1">러스트 \(기본\)<\/option>/);
  assert.match(html, /<option id="controlModeOptionKova" value="2">코바<\/option>/);
  assert.match(html, /저장하면 바로 반영돼요/);
  // The old stop-and-cruise-off wording must be gone.
  assert.doesNotMatch(html, /정차 후 반영|크루즈를 끄고 정차/);
  assert.doesNotMatch(html, /다음 시동부터 적용돼요/);
  const bundle = readFileSync(new URL("../js/generated/tools.js", import.meta.url), "utf8");
  assert.match(bundle, /ControlMode/);
});
