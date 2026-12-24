# K9 P·I·F 그림자 학습 로그 — `lateralLearn` / `lateralEvent` (1단계)

controlsd 가 **실제 제어에는 절대 쓰지 않고**, P/I/F 게인을 온라인으로 학습한다면 무엇을 왜 바꾸려
하는지 매 프레임 계산해 주행 로그(`rlog`)에 남기는 포크 필드다. 1단계는 **그림자(shadow)** 다:
계산·기록만 하고 `Pid`, `Torque`, 카드로 가는 값은 하나도 바뀌지 않는다.

- 설계: `handoff-tmp/k9-pif-adaptive-learning-spec.md` (2026-12-13)
- 코드: `rust/crates/controlsd/src/pif.rs`, `pif/{ring,filter,estimate,metrics,driver,log}.rs`,
  `input_decode.rs`(`yawRate` 등), `controller.rs`(샘플 구성), `publication.rs`(발행)
- 스키마: `openpilot/cereal/log.capnp` `ControlsState.lateralLearn @74`, `lateralEvent @75`
- 읽는 쪽: `device-automation/payloads/comma-k9-tuning-audit-*.py` (`appliedVersion >= 2` 게이트)

## 왜 필요한가

`lateralTuning`(69~73)은 "이번 프레임에 실제로 돌린 값"을 남긴다. 그 값이 왜 그런지, 게인이
모자란지 넘치는지, 개입이 게인 부족 때문인지 권한 한계 때문인지는 로그만으로는 알 수 없다.
P·I·F 학습을 실차에 붙이기 전에 **로그만으로 판단 근거를 검증**하기 위한 그룹이 이것이다.

## 모드

`LateralPifMode` (Params, int, 없으면 **1**):

| 값 | 의미 | 1단계 구현 |
|---|---|---|
| 0 | 끔: 학습 통계·`lateralLearn` 없음 (링·`lateralEvent` 진단은 계속 기록) | ✅ |
| 1 | 그림자: 계산·기록만 | ✅ |
| 2 | 제한 적용: `LateralPifApply` ON (`LateralTorqueCustom == 0` 일 때만) | ✅ 2026-12-24 |
| 3 | 전체 적용 | ✗ |

`LateralPifApply` (Params BOOL, 기본 0; Carrot Web `고급 토크 → 토크 계수` 의 P·I·F·D 자동학습 적용 토글)를
켜면 로그 `mode` 가 2 가 된다. `LateralTorqueCustom > 0` 이면 게이트 `custom` 이 학습과 적용을 같이 막는다.

적용 규칙(2026-12-24): `pid.gains.p/i/f/d` 를 학습값으로 초당 한도(`p 0.02`, `i 0.01`, `f 0.02`, `d 0.05`)로
슬루한다. 근거가 모자라면(10초 판정 창 10개 미만 · 게이트 통과 100초 미만 · 유효 IV 추정 없음) 또는 이
프레임이 게이트에 막히면(수동 조향·정지·저속·포화·고장 등 `holdReason != 0`) 현재 게인을 유지한다. 스위치를
끄면 차량 기본값으로 같은 한도로 슬루해 돌아간다.
학습 범위는 웹 설정 범위 전체다: `Kp/Ki/Kf 0.00~2.00` (LateralTorqueKpV/KiV/Kf 0~200 ×0.01),
`Kd 0.00~100.00` (LateralTorqueKd 0~10000 ×0.01). `Kd` 는 10초 창 `hunt > 1` 이면 +0.01×min(hunt,2),
`under > 0.10 ∧ hunt < 0.5` 이면 -0.005 (10분 예산 상향 0.10·하향 0.10), 개입 분류 Hunt/Counter 는 상향,
Assist 는 소폭 하향. D 항은 `lateral_torque.rs` 가 오차의 저역통과 미분(τ=0.08초)을 `Step.error_rate` 에 넣어
계산하고 기본 Kd=0 이면 기존 출력과 똑같다.

`modeEpoch` 는 모드가 바뀔 때마다 +1. 모드가 바뀌면 증거(IV·지표·에피소드·대역별 `Kf`
추정치)를 전부 버린다 — 모드를 가로지르는 표본은 어느 쪽 설정의 것도 아니기 때문이다.
요레이트 부호 가설이 뒤집힐 때(`yawSign` 전환)도 같다.

## 게이트 — `holdReason` 비트

`holdReason` 은 **그 프레임에 학습 표본을 막은 모든 이유**다(0이면 표본으로 씀).

| 비트 | 이름 | 조건 |
|---|---|---|
| 0 | `active` 아님 | 횡제어 비활성 |
| 1 | `custom` | `LateralTorqueCustom > 0` (수동 표) |
| 2 | `speed` | `v < 2.778 m/s` 또는 `v > 40 m/s` |
| 3 | `fault` | `steerFaultTemporary`·`steerFaultPermanent`·`!canValid`·`canTimeout` |
| 4 | `sensors` | `vehicleSensorsInvalid`·`invalidLkasSetting`·`lowSpeedAlert` |
| 5 | `model` | `modelV2` 검사 불통과 |
| 6 | `pressed` | `steeringPressed` 및 그 앞뒤 1.5 s |
| 7 | `saturated` | `saturated`·`limited`·`curvatureLimited`·`safetyLimited` |
| 8 | `nnff` | NNFF/NNFF-Lite 사용 (Kf 학습 정의가 깨짐) |
| 9 | `rate` | `|steerRate| > 150°/s` 또는 `|ȧ_des| > 1.5 m/s³` |
| 10 | `frozen` | 이벤트 후 동결 구간 |
| 11 | `value` | 비유한 값 |
| 12 | `yaw` | 열 토크 부호 자기검증 불일치 |

게이트는 두 종류다.

- **학습 정지** (`active`·`custom`·`fault`·`sensors`·`model`·`nnff`·`frozen`·`value`·`yaw`):
  표본뿐 아니라 1 Hz 판단·게인 변경·개입 반영까지 전부 멈춘다. 수동 표나 고장 중에 그림자
  게인이 움직이면 그 값은 어느 설정의 것도 아니다.
- **표본만 제외** (`speed`·`rate`·`saturated`·`pressed`): 이 프레임은 표본이 아니지만,
  이미 쌓인 증거로 하는 1 Hz 판단은 계속한다.

개입(6) 처리: 잡은 구간은 표본이 아니고, **놓은 뒤 3초 전까지의 IV 블록을 소급 폐기**하며
(필터 상태도 함께 재시작) 10초 지표 창도 버린다(개입 앞뒤 오염 차단, 설계 §8.4).

## `lateralLearn` 필드

`@0~@39` 는 설계안의 스키마를 그대로 쓴다. 1단계에서 `kpApplied/kiApplied/kfApplied` 는
**적용값이 아니라 그림자 값**이다(`mode == 1` 이면 항상).

| 필드 | 의미 |
|---|---|
| `mode` / `modeEpoch` | 위 표 |
| `holdReason` | 위 비트 |
| `kpApplied` / `kiApplied` / `kfApplied` | 그림자가 들고 있는 게인(현재 속도 대역 보간) — **적용 안 됨** |
| `kpTarget` / `kiTarget` | 학습기가 지금 들고 있는 값의 목표(개입 경로까지 반영해 매 프레임 동기화) |
| `kfL` / `kfM` / `kfH` | 대역별 `Kf` (L [2.778, 8.33) / M [8.33, 15) / H [15, ∞) m/s) |
| `gHatL` / `gHatM` / `gHatH` | 폐루프 도구변수(IV)로 추정한 제어기 좌표계 이득 `Ĝ_b` (토크는 PID 내부 부호, `u_req` 는 차량 명령 부호라 부호를 뒤집어 넣는다) |
| `nEffL/M/H` | 대역별 유효 증거(초). 60초 미만이면 `gHat` 는 NaN |
| `confF` | `c_f = 1 - exp(-n_eff/240)` |
| `factorRef` | `Kf` 기준이 된 `latAccelFactor` |
| `huntScore` / `underTrack` | 10초 창의 헌팅 점수 / 추종 부족비 |
| `kpCap` | `0.75·Kp_crit(d̂, τ=0.25, Ĝ_H)` — 진단용. 2026-12-24부터 Kp 상한은 웹 범위 `KP_MAX=2.00` 이다 |
| `biasE` | 플래토 회귀 절편(Ki 몫) |
| `carryOver` | 정상상태 플래토 3초 평균의 곡선 반대방향 오차(적분 잔차) |
| `kiCap` | `KI_MAX=2.00` (2026-12-24부터 `0.35·Kp` 결합 상한 없음) |
| `kdApplied` / `kdTarget` @77/@78 | 학습 Kd 와 목표 (version 3) |
| `kfConflict` | 플래토 기울기(>0.08)와 IV 불일치 |
| `kfAtBound` | 어떤 `Kf` 가 0.00/2.00 경계 |
| `iHigh` | `|I| > 0.35` |
| `authorityShort` | 카드/한계가 요청을 깎는 중 |
| `satFracL/M/H` | 대역별 포화 프레임 비율 — **횡제어 활성 프레임 전체** 기준(게이트 밖에서 센다) |
| `classA` / `classB` / `classC` | 드라이브 누적 개입 분류: 게인부족 / 되감음·헌팅 / 권한한계 |
| `validationStage` / `validationMask` | 1 / 1 (1단계) |
| `cacheAccepted` / `cacheRejectReason` | 1단계 미구현(항상 false / 0) |
| `droppedLearningFrames` | 소급 폐기한 1초 블록 수 |
| `version` @40 | 3 — 이 필드 집합의 판. 2 는 Kd(@77~) 이전, 1 은 IV 진단(@61~) 이전, 0 은 그룹 자체가 없는 옛 로그 |
| `aYaw` @41 | `yawSign·v·yawRate` — 독립 횡가속 |
| `aDes` @42 | 목표 곡률·v² |
| `yawSign` @43 | 요레이트 부호 가설(+1/-1) |
| `yawAgree` @44 | 그 가설의 누적 동의도(-1..1) |
| `error` / `errorLp` @45/@46 | 제어 오차, 0.2 Hz 저역통과 값 |
| `uReq` / `uCan` @47/@48 | 요청 토크, 지난 프레임에 카드가 실제 보낸 토크 |
| `pTerm` / `iTerm` / `fTerm` @49~@51 | PID 항 |
| `canRaw` @52 | `carOutput.torqueOutputCan` |
| `episodes` / `uncertain` @53/@54 | 검출/미분류 개입 |
| `kiPlateaus` / `kpWindows` @55/@56 | 회귀 점 수 / 닫힌 10초 창 수 |
| `yawRate` @57 | `carState.yawRate` 원값 |
| `envelopeAlpha` @58 | 1.0 (2단계까지) |
| `eventsDropped` @59 | 5초 큐(8칸)가 담지 못해 기록하지 못한 이벤트 창 수. 모드 0은 `lateralLearn` 자체를 쓰지 않으므로 이 값도 보이지 않는다(이벤트 창은 `lateralEvent`로 계속 남는다) |
| `runId` @60 | controlsd 실행마다 다른 값(프로세스 시작 시각의 ms, 하위 32비트). 감사기는 `runId`별로 `eventsDropped` 최댓값을 구해 합산하므로, 재시작이 카운터를 같은 값으로 되돌려도 유실 총계가 맞는다. 0이면 옛 로그(실행 구분 불가). 32비트 ms라 49.7일마다 순환하지만 한 부팅 안에서는 충돌하지 않는다 |

### IV 진단 — `@61~@76` (`version >= 2`)

`nEffL/M/H` 는 **유효 추정이 나온 뒤에만** 갱신된다. 그래서 학습이 한 번도 성립하지 않은
주행은 `nEff 0` 만 남고, 그것이 "증거가 없다"인지 "60초가 안 됐다"인지 "요구량이 모자랐다"인지
"통계가 거부됐다"인지 "부호 전환으로 지워졌다"인지 로그로는 알 수 없었다. 세 대역 각각에
그 내부 상태를 그대로 싣는다.

| 필드 | 의미 |
|---|---|
| `ivCommittedL/M/H` | 확정(committed) 증거 초. `nEff` 가 유효 추정 뒤에만 움직이는 것과 달리 이 값은 항상 쌓인 양이다 |
| `ivPendingL/M/H` | 3블록 보류에 걸려 아직 확정되지 않은 1초 블록 수 |
| `ivDemandRejectedL/M/H` | 게이트를 통과했지만 필터된 `|z|` 가 `Z_MIN`(0.30 m/s²) 미만이라 표본이 되지 않은 프레임 |
| `ivNonfiniteRejectedL/M/H` | 게이트를 통과했지만 값이 유한하지 않아 버린 프레임 |
| `ivRejectMaskL/M/H` | 지금 `estimate()` 를 막는 조건 비트(아래). 0 이면 유효 추정 |
| `yawSignSwitchCount` | 이번 controlsd 실행에서 부호 가설이 뒤집힌 횟수 |

`ivRejectMask` 비트(`pif::estimate::reject`):

| 비트 | 이름 | 조건 |
|---|---|---|
| 0 | `ROWS` | 확정된 행이 2개 미만 |
| 1 | `SHORT` | `ivCommitted` < 60초 |
| 2 | `VAR` | `Var(z)` < 0.05 |
| 3 | `COV` | `|Cov(z,u)|` < 0.001 |
| 4 | `GAIN` | `|Ĝ|` 가 0.05~20 밖 |
| 5 | `NONFINITE` | 통계 값이 유한하지 않음 |

- 카운터는 epoch 가 바뀌면(`yawSign` 전환·모드 변경·`reinit`) 증거와 함께 0 으로 돌아간다.
- 부호 가설은 `yawAgree < -0.2` 에서 -1 로, **`yawAgree > +0.1` 일 때만** +1 로 돌아온다.
  경계 하나만 쓰면 -0.21 근처에서 매 프레임 다시 결정되어 IV 증거·`Kf` 추정·지표·개입 분석이
  반복해서 지워진다(d7 평균 -0.21). 밴드 안에서는 지금 가설을 유지한다.

## `lateralEvent` — 오류 이벤트의 직전 창

트리거(`triggerMask`):

| 비트 | 이름 | 조건 |
|---|---|---|
| 0 | `faultTemporary` | `steerFaultTemporary` 상승 |
| 1 | `faultPermanent` | `steerFaultPermanent` 상승 (현대 레거시는 항상 false) |
| 2 | `canInvalid` | `!canValid` 상승 |
| 3 | `canTimeout` | `canTimeout` 상승 |
| 4 | `saturated` | 포화 1.5초 지속 (에피소드당 1회) |
| 5 | `sensorsInvalid` | `vehicleSensorsInvalid` 상승 |
| 6 | `invalidLkas` | `invalidLkasSetting` 상승 |
| 7 | `lowSpeedAlert` | `lowSpeedAlert` 상승 |

- 같은 비트는 2초 디바운스, 다른 비트는 동시에 설 수 있다.
- 트리거 시 **직전 3초(300프레임) 창**을 뜨고(1초 창은 3초에 포함), 그 3초 IV 블록을 소급
  폐기하고, 스트레스 `S` 에 따라 30/60/180초 학습을 동결한다. 동결은 **연장만 된다** — 약한
  후속 이벤트가 강한 이벤트의 동결을 줄이지 않는다. 동결을 시작한 프레임은 그 이벤트의
  `holdReason`에도 `frozen` 비트가 선다. 사용 가능한 스트레스 신호가 하나도 없으면 가장 긴
  동결(180초)로 본다.
  `S = max(|u|pk/0.90, |steerRate|pk/200, |aYaw|pk/3.0)` (카드 한계 정규화·canRate는 2단계).
- 이벤트는 **5초 스티키**: 같은 스냅샷을 5초 동안 매 프레임 다시 써서 qlog 10:1 데시메이션에
  잘리지 않게 한다. 연속 트리거는 큐(최대 8개)에 들어가 **각자 5초씩** 나가므로 앞 이벤트가
  뒤 이벤트에 덮이지 않는다. 5초는 큐에 들어간 시각이 아니라 **그 이벤트가 발행되기 시작한
  시각**부터 센다(50 ms 뒤 이벤트도 자기 5초를 온전히 받는다). 한 비트는 2초 디바운스라
  5초에 최대 3번까지 설 수 있으므로 이론상 20개가 넘을 수 있다. 큐(8칸)를 넘긴 창은
  `eventsDropped`로만 남는다.
- `eventId` 는 controlsd 재시작 시 0부터 다시 시작한다. 감사기는 `eventId` + 직전 관측과의
  간격(1.5초 이내) + 식별에 쓰는 값(트리거·창 길이·요청/전달 토크·조향비율·stress·포화율·
  holdReason) 동일로 한 이벤트의 반복을 판정한다. 값이 다르거나 시간이 벌어지면 별개 사건이다.

| 필드 | 의미 |
|---|---|
| `peakTorqueReq` / `peakTorqueCan` / `peakCanRate` | 창 안 절대 최대 |
| `peakSteerAngle` / `peakSteerRate` / `peakAccel` / `peakCurvature` | 절대 최대 |
| `peakDriverTorque` / `peakSpeed` | 절대 최대 / 최고 속도 |
| `tBefore` | `peakSteerRate` 의 트리거 대비 시각(초, 음수=이전) |
| `stressScore` | 위 `S` |
| `stressRef` / `capKp`·`capKi`·`capKf*` | 2단계 전까지 NaN |
| `aYawMax` / `aYawMin` / `errorMax` / `errorMin` / `uReqMax` / `uReqMin` | 부호 보존 극값 |
| `tTorqueReq` / `tTorqueCan` / `tSteerRate` / `tAccel` / `tDriverTorque` / `tError` / `tAYaw` | 각 극값의 시각 — **모두 같은 프레임이 아니다** |
| `holdReason` | 트리거 프레임의 게이트 |
| `satFrac` | 창 안 포화 비율 |

창 안에 **유효 표본이 하나도 없는 신호는 0이 아니라 NaN**으로 발행한다(결측과 "측정된 0"을
구분한다). 극값의 시각 필드도 같은 규칙이다.

## 계산 요약

```text
Ĝ_b   = Cov_w(z, ã) / Cov_w(z, ũ)          z = LP0.3(a_des), ã = LP0.3(v·yawRate),
                                            ũ = LP0.3(-u_req(t - d̂))   # PID 내부 부호
조건  : n_eff ≥ 60 s, Var(z) ≥ 0.05, |Cov(z,ũ)| ≥ 1e-3, 0.05 ≤ |Ĝ| ≤ 20
c_f   = 1 - exp(-n_eff/240)
Kf_tgt= clip( (factor/Ĝ)^c_f , 0.00, 2.00 )        # 증거 0 → 1.0 (물리 권위), 2026-12-24 웹 범위
슬루  : ln Kf += clip((1/30)(ln tgt - ln Kf), -0.05/60, +0.03/60) per 1 s
대역 갱신 : 학습이 허용된 1 Hz 틱마다 `Kf` 대역 추정(저속 대역 L 포함). Kp/Ki 판단만 30 km/h 이상.
Kp    : H = max(H_rev/8, r_bp/0.6);  H>1 → Kp×(1-0.05·min(H,2)) (10초 창, ≤0.05/창)
        U = median(max(0, s·ē)/|a_des|);  U>0.10 ∧ H<0.5 ∧ 3창 연속 → +0.01
        상한 = KP_MAX 2.00 (웹 범위 전체). kpCap(0.75·Kp_crit)은 진단 로그만.
Ki    : 플래토(|ȧ_des|<0.15, |ė|<0.15, ≥4 s, 앞 2.5 s 제외) 회귀 ē = β·ā_des + b
        β>0.08 → kfConflict,  (ē - β·ā_des)>0.04 인 플래토가 최근 12개 중 8개 → 2분에 +0.01
        (기울기 몫은 Kf 소관이라 제외, kfConflict 이면 상향 보류)
        carry-over>0.08 → ×0.95 (≤60초 간격),  Ki ∈ 0.00~2.00
Kd    : 10초 창 H>1 → +0.01·min(H,2);  U>0.10 ∧ H<0.5 → -0.005  (10분 예산 상향 0.10 / 하향 0.10)
        개입 Hunt +0.02·w, Counter +0.01·w, Assist -0.005·w;  범위 0.00~100.00
        D = ė_lp(τ=0.08초)·Kd,  기본 Kd=0 이면 기존과 동일
개입  : 원인은 잡은 구간 앞 1.5 s 통계, **방향은 잡은 구간의 운전자 토크 평균**으로
        A_under / A_sat / B_over / B_hunt / 제외 / 미분류 (방향지시등·급조타는 개입 중도 검사)
        상향 ΣΔln ≤ 0.05/10분(실제 Kp+Kf 변화량 합), 하향 ≤ 0.08/10분
```

## 1단계에서 **하지 않는** 것 (정직하게)

- 영속화·LKG·캐시(`LateralPifState`/`Lkg`/`Env`) — 아직 없음 (재시동하면 학습값 초기화)
- 카드 CAN 정수 대조(`steerMax` 미확보), `controlsMismatch` 입력, LKAS/MDPS 원시 비트
- `Kf` 대역 병합·저속 버킷 재정의(`torqued`) — `torqued` 는 10 km/h 하한만 이미 반영
- `τ`(EPS 1차 지연) 실측: 0.25초 가정. `kpCap` 은 그 가정 위의 값이다

## 감사에서 읽는 법

- `lateralTuning.appliedVersion >= 2` 일 때만 `lateralLearn`·`lateralEvent` 를 읽고, 각
  그룹도 `version >= 1` 을 확인한다. 0/1 이면 "not collected" (옛 로그를 0으로 읽지 않는다).
  IV 진단 필드(`@61~`)는 `lateralLearn.version >= 2` 일 때만 유효하다.
- `nEff == 0` 은 "표본이 없었다"가 아니다. `ivCommitted`·`ivDemandRejected`·`ivRejectMask` 를
  같이 본다: 확정 증거가 쌓이는 중인지(committed > 0, SHORT), 요구량이 모자랐는지
  (demandRejected 큼), 통계가 거부됐는지(VAR/COV/GAIN).
- 이벤트는 `Event.valid=false` 프레임에서도 읽는다 — CAN 고장이 바로 그 이벤트의 원인이다.
- `mode == 1` 이면 `kpApplied` 등은 **그림자 값**이다. 실제 적용값은 `lateralTuning.kp/ki/kf`.
- `holdReason` 분포로 "자료가 없는 이유"를 본다. `pressed`·`saturated` 가 대부분이면 그 주행은
  학습 근거가 거의 없다는 뜻이다.
- `gHat`/`nEff` 가 비어 있으면(60초 미만) `kfL/M/H` 는 아직 1.0 에 머문다 — 정상이다.
- `yawAgree` 가 음수로 누적되면 요레이트 부호 가설(`yawSign`)이 뒤집힌다. `yawSign` 이 -1 인
  주행은 부호 규약 확인이 필요한 로그다. `yawSignSwitchCount` 가 크면 가설이 흔들린 것이고,
  그 주행의 IV 증거는 여러 번 지워졌다는 뜻이다.

## 유지 규칙

필드 번호·비트는 wire 계약이다. 한쪽을 고치면 **함께** 고친다.

1. `openpilot/cereal/log.capnp` (`LateralLearn` / `LateralEvent`)
2. `rust/crates/controlsd/src/pif/log.rs` + `publication.rs`
3. `device-automation/payloads/comma-k9-tuning-audit-*.py`
4. 이 문서
