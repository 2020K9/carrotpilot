"use strict";

// 제어 방식 (ControlMode): 1 = 러스트 (default), 2 = 코바.
// The value is a device Params entry. controlsd re-reads it every 0.2 s and
// plannerd every 0.04 s regardless of speed or cruise, so a change made here
// applies at once. On a ControlMode change controlsd also swaps the per-mode
// settings profile (ControlModeProfiles): the leaving mode's keys are saved
// and the entering mode's saved keys (or defaults) are restored.
//
// 코바 세부 스위치 5개와 저속 학습 초기화 버튼은 ControlMode가 2(코바)일 때만
// 보인다. 스위치 5개도 저장하면 바로 반영되고, 저속 학습 초기화도 실행 중인 controlsd에 요청한다 (약 0.2초 주기).

const PARAM_NAME = "ControlMode";
const VALUES = new Set(["1", "2"]);
const PARAM_SOURCE = "web_ui";
const CONTROL_MODE_KOVA = "2";

// The five Kova switches, in the order the group shows them. Each is a
// PERSISTENT BOOL Params key ("1" on, "0" off, default on).
const KOVA_SWITCHES = [
  { id: "kovaLaneCenteringSwitch", param: "KovaLaneCentering" },
  { id: "kovaLowSpeedCenteringSwitch", param: "KovaLowSpeedCentering" },
  { id: "kovaCurveSlowdownSwitch", param: "KovaCurveSlowdown" },
  { id: "kovaApproachSlowdownSwitch", param: "KovaApproachSlowdown" },
  { id: "kovaLaunchProfileSwitch", param: "KovaLaunchProfile" },
];
const LEARNED_PARAM = "KovaLaneCenteringLearned";
const DETAILS_ID = "kovaControlDetails";
const RESET_BUTTON_ID = "kovaLearnedResetButton";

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

function switchValue(stored) {
  // Anything but an explicit "0" is on: that is the Params default "1".
  return String(stored ?? "1").trim() !== "0";
}

function initControlMode() {
  const select = document.getElementById("controlModeSelect");
  if (!select || select.dataset.controlModeBound === "1") return;
  select.dataset.controlModeBound = "1";

  const details = document.getElementById(DETAILS_ID);
  const resetButton = document.getElementById(RESET_BUTTON_ID);
  const switches = KOVA_SWITCHES.map((entry) => ({
    ...entry,
    input: document.getElementById(entry.id),
  })).filter((entry) => entry.input);

  // The 세부 스위치 are only meaningful in Kova mode (러스트 모드에서는 어떤
  // 코바 코드도 돌지 않는다).
  const showDetails = (mode) => {
    if (details) details.hidden = mode !== CONTROL_MODE_KOVA;
  };

  const setSwitchEnabled = (enabled) => {
    for (const entry of switches) entry.input.disabled = !enabled;
    if (resetButton) resetButton.disabled = !enabled;
  };

  const applySwitches = (values) => {
    for (const entry of switches) {
      const on = switchValue(values?.[entry.param] ?? "1");
      entry.input.checked = on;
      entry.input.dataset.committedValue = on ? "1" : "0";
    }
  };

  const load = async () => {
    if (typeof bulkGet !== "function") return;
    const names = [PARAM_NAME, ...KOVA_SWITCHES.map((entry) => entry.param)];
    try {
      const values = await bulkGet(names);
      const current = normalizeValue(values?.[PARAM_NAME] ?? "1");
      select.value = current;
      select.dataset.committedValue = current;
      select.disabled = false;
      applySwitches(values);
      setSwitchEnabled(true);
      showDetails(current);
    } catch {
      // A failed read must not look like a stored 러스트: say so and leave the
      // controls disabled until a later read succeeds.
      select.disabled = true;
      select.dataset.committedValue = "";
      showDetails("1");
      setSwitchEnabled(false);
      for (const entry of switches) entry.input.checked = false;
      toast(
        text("control_mode_read_error", "제어 방식을 읽지 못했어요. 잠시 후 다시 열어 주세요."),
        "error",
      );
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
      showDetails(next);
      toast(
        text("control_mode_saved", "제어 방식을 저장했어요. 바로 반영돼요."),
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

  for (const entry of switches) {
    entry.input.addEventListener("change", async () => {
      const previous = entry.input.dataset.committedValue ?? "1";
      const next = entry.input.checked ? "1" : "0";
      if (next === previous) return;
      entry.input.disabled = true;
      try {
        if (typeof setParam !== "function") {
          throw new Error(text("kova_switch_error", "스위치를 저장하지 못했어요."));
        }
        await setParam(entry.param, next, { source: PARAM_SOURCE });
        entry.input.dataset.committedValue = next;
        toast(
          text("kova_switch_saved", "저장했어요. 바로 반영돼요."),
          "success",
        );
      } catch (error) {
        entry.input.checked = previous === "1";
        toast(
          error?.message || text("kova_switch_error", "스위치를 저장하지 못했어요."),
          "error",
        );
      } finally {
        entry.input.disabled = false;
      }
    });
  }

  if (resetButton) {
    resetButton.addEventListener("click", async () => {
      const question = text(
        "kova_learned_reset_confirm",
        "저속 학습값을 지울까요? 실행 중에도 초기화를 요청해 다시 배워요.",
      );
      const accepted = typeof appConfirm === "function"
        ? await appConfirm(question)
        : (typeof window !== "undefined" && typeof window.confirm === "function"
          ? window.confirm(question)
          : false);
      if (!accepted) return;
      resetButton.disabled = true;
      try {
        if (typeof removeParam !== "function") {
          throw new Error(text("kova_learned_reset_error", "저속 학습값을 지우지 못했어요."));
        }
        await removeParam(LEARNED_PARAM, { source: PARAM_SOURCE });
        toast(
          text("kova_learned_reset_done", "저속 학습값을 지웠어요. 실행 중에도 초기화를 요청해 다시 배워요."),
          "success",
        );
      } catch (error) {
        toast(
          error?.message || text("kova_learned_reset_error", "저속 학습값을 지우지 못했어요."),
          "error",
        );
      } finally {
        resetButton.disabled = false;
      }
    });
  }

  // Another screen (the device, a profile apply, a steering-wheel change) can
  // write the same Params: follow it instead of showing a stale value.
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("carrot:paramchange", (event) => {
      const name = String(event?.detail?.name ?? "");
      const value = event?.detail?.value;
      if (name === PARAM_NAME) {
        const current = normalizeValue(value);
        select.value = current;
        select.dataset.committedValue = current;
        showDetails(current);
        return;
      }
      const entry = switches.find((candidate) => candidate.param === name);
      if (entry) {
        const on = switchValue(value);
        entry.input.checked = on;
        entry.input.dataset.committedValue = on ? "1" : "0";
      }
    });
  }

  load();
}

globalThis.CarrotToolsControlMode = { init: initControlMode, PARAM_NAME, KOVA_SWITCHES };

export { PARAM_NAME, KOVA_SWITCHES, initControlMode };
