# K9 횡제어 감사 로그 — `lateralTuning` / `lateralOffReason` / `lateralFlags`

controlsd 가 매 프레임 **실제로 돌린** 횡제어 값과, 횡제어가 꺼져 있던 이유를 주행 로그(`rlog`)에 남기는 포크 필드다.
코드는 `rust/crates/controlsd/src/applied.rs`(wire 계약) · `lateral.rs`(값 기록) · `controller.rs`(게이트) · `publication.rs`(발행),
읽는 쪽은 `device-automation/payloads/comma-k9-tuning-audit-20261212-02.py` 다.

## 왜 필요한가

`carParams` 는 주행 시작 시점의 값만 남는다. 실제 주행 값은 그 뒤에 바뀐다.

- `LateralTorqueCustom` / `LateralTorqueAccelFactor(1500)` / `Friction(131)` / `KpV(140)` / `KiV(20)` / `Kf(85)` / `Kd(0)` — 10프레임마다 다시 읽는다.
- `CustomSR`, `SteerActuatorDelay`, `LatSmoothSec`, `CenterToFrontRatio` — 파라미터·liveParameters 에서 온다.
- `liveTorqueParameters`(토크 추정)와 `liveDelay`(지연)는 주행 중 계속 갱신된다.

그래서 감사에서 `SETTINGS log`(시작값 `laf 2.300`)와 실제 적용값(`laf 1.500`)이 어긋나 보였다. 이 그룹이 그 혼선을 없앤다.

## 스키마

`openpilot/cereal/log.capnp` 의 `ControlsState` 업스트림 마지막 ordinal `@68` 뒤에 `@69~@73` 로만 덧붙였다.
`LateralTuning`·`LateralOff` 는 중첩 struct/enum 이라 부모 ordinal 을 쓰지 않는다. 기존 필드·union·ordinal 은 그대로이고, 이 필드를 모르는 옛 리더는 통째로 무시한다.

| 필드 | 내용 |
|---|---|
| `lateralTuning @69` | 아래 표의 튜닝 값 (`LateralTuning`) |
| `lateralOffReason @70` | 이 프레임에 횡제어를 막은 첫 검사 (`LateralOff`, 0~13) |
| `lateralFlags @71 :UInt32` | 같은 프레임에 참이던 조건 전부 (23비트) |
| `lateralAngleErrorDeg @72` | 조향각 오차(도), 활성 프레임만, 아니면 NaN |
| `lateralCurvatureError @73` | 곡률 오차(1/m), 활성 프레임만, 아니면 NaN |

### `appliedVersion` — 존재 표시

`LateralTuning.appliedVersion @21` 이 `1` 이상이면 controlsd 가 이 그룹을 쓴 로그다.
`2` 는 여기에 더해 아래 `lateralLearn @74` · `lateralEvent @75` (P·I·F 그림자 학습,
[`k9-pif-shadow-log.md`](k9-pif-shadow-log.md)) 도 같은 프레임에 기록됐다는 뜻이다.
이 필드가 생기기 전에 기록된 로그를 새 스키마로 읽으면 **예외 없이 전부 0**(`custom 0`, `laf 0.000`, `lateralOffReason=active`)으로 복호화된다.
그래서 감사는 `appliedVersion >= 1` 일 때만 적용값·해제 사유를, `>= 2` 일 때만 그림자 학습 그룹을 읽고, 아니면 `not collected` 로 적는다.

## `LateralTuning` (실제 적용값)

| 필드 | 의미 |
|---|---|
| `custom` | `LateralTorqueCustom` 을 읽은 값 (1 = 커스텀 표) |
| `customGains` | 아래 p/i/f/d 가 `LateralTorque*` 키에서 온 것인지 |
| `latAccelFactor` / `friction` / `latAccelOffset` | 토크 표의 계수 |
| `kp` / `ki` / `kf` / `kd` | PID 게인 (속도 스케줄 게인은 NaN) |
| `customSteerRatio` | `CustomSR` 을 읽은 값 (0 = 끔) |
| `steerRatio` | 차량 모델이 실제로 쓴 조향비 |
| `steerActuatorDelay` | 계획을 지연 보정한 값(초) |
| `centerToFrontRatio` | 무게중심–앞축 / 축거 |
| `latSmoothSec` | `LatSmoothSec` (초) |
| `stiffnessFactor` / `angleOffsetDeg` / `roll` | 차량 모델에 넣은 liveParameters 값 |
| `liveDelay` | 계획 보정에 쓴 liveDelay |
| `nnff` / `nnffLite` | 신경망 피드포워드 사용 여부 |
| `torqueSource` | 0 = carParams 표, 1 = live 추정, 2 = `LateralTorque*` 키 |

`torqueSource` 는 "파라미터가 켜져 있으면 keys" 로 추론하지 않고, **계수를 실제로 바꾼 지점**에서 기록한다(`lateral.rs` `live()` → 1, `refresh()` 커스텀 적용 → 2, 커스텀 해제로 carParams 값 복귀 → 0).

## `lateralOffReason` (controllsd 검사 순서)

| 코드 | 이름 | 조건 |
|---|---|---|
| 0 | `active` | 이 프레임에 횡제어를 했다 |
| 1 | `noSelfdrive` | selfdriveState 가 current 아님 (시동/종료) |
| 2 | `notEngaged` | selfdrive 비활성 + AlwaysLateral 아님 |
| 3 | `alwaysGear` | AlwaysLateral 켜졌지만 주행 기어 아님 |
| 4 | `jetlinkLost` | AlwaysLateral 이 모델 링크 끊김으로 막힘 |
| 5 | `latDisabled` | `carState.latEnabled` false (LKAS off / 차 버튼) |
| 6 | `faultTemp` | `steerFaultTemporary` |
| 7 | `faultPerm` | `steerFaultPermanent` |
| 8 | `standstill` | standstill 조향 미지원 차에서 정차 |
| 9 | `lowSpeed` | `minSteerSpeed`(0.3 m/s 바닥) 이하 |
| 10 | `suspended` | 횡제어를 요청했는데 `LatSuspendAngleDeg` 타이머가 거부 |
| 11 | `startup` | readiness 게이트 미통과 |
| 12 | `vehicleFault` | `vehicleFault` |
| 13 | `impactReboot` | `ImpactDashcamReboot` (매니저가 워커를 비우는 중) |

`suspend.update()` 는 이 기능 이전과 똑같이 **매 프레임** 호출한다(1초 진입 / 0.5초 해제 타이머). 그래서 `suspended` 는 "요청했는데 거부된" 프레임만 참이다.

## `lateralFlags` (23비트)

| 비트 | 이름 | 참이 되는 조건 |
|---|---|---|
| 0 | `pressed` | 운전자가 핸들을 잡음 |
| 1 | `gas` | 가속 페달 |
| 2 | `brake` | 브레이크 |
| 3 | `sat` | steer-limit 타이머가 찼다(포화) |
| 4 | `curvLimit` | `clip_curvature` 가 목표 곡률을 깎았다 |
| 5 | `safetyLimit` | 카드가 요청 토크/곡률/조향각을 따라오지 못했다(`safety_limited`). **횡제어가 켜진 프레임에만** 갱신한다 — AlwaysLateral 은 selfdrive 비활성이어도 횡제어를 하므로 함께 포함된다(2026-12-13 이전에는 `selfdrive.active` 에서만 갱신해 AlwaysLateral 구간에서 옛 값이 남았다) |
| 6 | `belowMinSpeed` | 최소 조향 속도 이하 |
| 7 | `standstill` | 정차 |
| 8 | `disable` | `latEnabled` false |
| 9 | `faultTemp` | 일시 조향 결함 |
| 10 | `faultPerm` | 영구 조향 결함 |
| 11 | `suspended` | suspend 타이머가 거부 |
| 12 | `startup` | readiness 미통과 |
| 13 | `vehicleFault` | 차량 결함 |
| 14 | `always` | AlwaysLateral 이 **selfdrive 비활성 상태에서** 횡제어를 잡고 있다 |
| 15 | `jetlinkLost` | AlwaysLateral 을 요청한 상태에서 모델 링크가 끊김 |
| 16 | `impactReboot` | 임팩트 리부트 |
| 17 | `laneMissing` | 레인 모드인데 계획에 해가 없다 |
| 18 | `liveTorque` | 표에 들어간 계수가 **live 추정** (`torqueSource == 1`) |
| 19 | `modelStale` | modelV2 검사 불통과 |
| 20 | `softHold` | `carState.softHold` |
| 21 | `distracted` | 운전자 감시가 산만 |
| 22 | `softDisabling` | selfdrived 가 soft-disable 중 |

## 오차 필드

`lateralAngleErrorDeg = (angle - steer_angle)` 의 `angle` 은 `lateral.update()` 가 돌려준 **목표 조향각**이다(각도 제어: `vm.steer(-curvature)+offset`, 토크 제어: 같은 식). 즉 목표각 − 측정각이 조향 오차다. 비활성 프레임은 NaN 이다.
`lateralCurvatureError = desired - 실제 곡률` 로 같은 프레임의 곡률 오차다.

## 감사 쪽에서 읽는 법

- `SETTINGS applied` — 이 그룹의 값(값 세트별 비율·전환), `SETTINGS params`(현재 저장소), `SETTINGS log`(carParams 시작값)와 3줄 대조.
- `REL` — `lateralOffReason` 별 비율·에피소드, 플래그 비율, 활성 중 각도·곡률 오차.
- CAN 정수 대조 — `carOutput.actuatorsOutput.torqueOutputCan` 은 `limits.rs` `driver_limit` 까지 끝난 정수 CAN 값이다. 감사는 `round_half_even(요청 f32 → f64 × 프로파일 최대 409/384/270/255)` 로 재현한다.
- 한계 — `sanitize::apply` 가 비유한 토크를 0으로 만들면 reason 은 `active` 그대로이고 오류는 controlsd 로그에만 남는다(rlog 로는 안 보인다). qlog 는 데시메이션이 있어 요청/출력 페어링이 20ms 최근접 매칭이다.

## 유지 규칙

enum 코드·비트 번호는 wire 계약이다. 한쪽을 고치면 **함께** 고친다.

1. `rust/crates/controlsd/src/applied.rs`
2. `device-automation/payloads/comma-k9-tuning-audit-20261212-02.py` 의 `LATERAL_OFF` / `LATERAL_FLAG` 두 벌(맨 위 상수 + ANALYZE 문자열 안)
3. 이 문서

P·I·F 그림자 학습 그룹(`lateralLearn` / `lateralEvent`)은 [`k9-pif-shadow-log.md`](k9-pif-shadow-log.md) 가 따른다:
`log.capnp` · `controlsd/src/pif/log.rs` · `publication.rs` · 감사 스크립트 · 그 문서.
