"use strict";

// 제어 방식 (ControlMode): 1 = 러스트 (default), 2 = 코바.
// The value is a device Params entry; controlsd and plannerd read it once at
// start, so a change made here while parked applies from the next start.

const PARAM_NAME = "ControlMode";
const VALUES = new Set(["1", "2"]);
const PARAM_SOURCE = "web_ui";

function text(key, fallback) {
  return typeof getUIText === "function" ? getUIText(key, fallback) : fallback;
}

function toast(message, tone) {
  if (typeof showAppToast === "function") {
    showAppToast(message, { tone });
  }
}

function normalizeValue(value) {
  const candidate = String(value ?? "").trim();
  return VALUES.has(candidate) ? candidate : "1";
}

function initControlMode() {
  const select = document.getElementById("controlModeSelect");
  if (!select || select.dataset.controlModeBound === "1") return;
  select.dataset.controlModeBound = "1";

  const load = async () => {
    if (typeof bulkGet !== "function") return;
    try {
      const values = await bulkGet([PARAM_NAME]);
      const current = normalizeValue(values?.[PARAM_NAME] ?? "1");
      select.value = current;
      select.dataset.committedValue = current;
      select.disabled = false;
    } catch {
      select.disabled = false;
      select.value = normalizeValue(select.dataset.committedValue ?? "1");
    }
  };

  select.addEventListener("change", async () => {
    const previous = select.dataset.committedValue ?? "1";
    const next = normalizeValue(select.value);
    if (next === previous) return;
    select.disabled = true;
    try {
      if (typeof setParam !== "function") {
        throw new Error(text("control_mode_error", "제어 방식을 저장하지 못했어요."));
      }
      await setParam(PARAM_NAME, next, { source: PARAM_SOURCE });
      select.dataset.committedValue = next;
      toast(
        text("control_mode_saved", "제어 방식을 저장했어요. 다음 시동부터 적용돼요."),
        "success",
      );
    } catch (error) {
      select.value = previous;
      toast(
        error?.message || text("control_mode_error", "제어 방식을 저장하지 못했어요."),
        "error",
      );
    } finally {
      select.disabled = false;
    }
  });

  load();
}

globalThis.CarrotToolsControlMode = { init: initControlMode, PARAM_NAME };

export { PARAM_NAME, initControlMode };
