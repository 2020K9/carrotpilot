# 2027-01-02 상류 이식 백업 (base `8e3371fdc5` → new `63547f23c2`)

- 기준 base: `8e3371fdc56aa853a002c9cb6719fbf4d26088e1`
- 새 코드 커밋(웹 프리빌드 제외): `15953812567cd8179aeb466f03bd00094ee21c75`
- 새 HEAD(호환 수정 포함): `408c7eaf73b4e44d52e7cc6a3d7fde9f20a124bd`
- 웹 프리빌드 커밋: `63547f23c2af6dd29952f2a2aba146036d3047e5` (프리빌드 manifest `openpilot_commit`은 빌드 시점 코드 커밋 `1595381256…`)
- 브랜치: `rust` (fast-forward `8e3371fdc5..63547f23c2`)
- 이 백업은 `backups/2027-01-02/`에만 있으며 `rust` 빌드 입력과 무관합니다.

## 영역별 백업 (각 `before/`는 `8e3371fdc5` 원본, `diff.patch`는 base→HEAD, `NOTE.md`는 요약·되돌리기)

| 번호 | 영역 | 요약 | 커밋 |
|---|---|---|---|
| 01 | [01-parallax-v447](./01-parallax-v447/NOTE.md) | Parallax V4.4.7 로컬 러스트 이식(rev425, 225텐서·read stride 343·request_path·plan_own_speed·no-window 324) | `deb03ea11b` |
| 02 | [02-kova-centering](./02-kova-centering/NOTE.md) | 코바 램프 가운데 맞춤 2커밋(흐린 바깥선·0.5초 램프다운·히스테리시스) | `5cfc3168d3` |
| 03 | [03-webhook-removal](./03-webhook-removal/NOTE.md) | 내장 상류 디스코드 웹후크 제거(미설정 시 빈 값, 사용자 설정만 사용) | `0cd7f59f64` |
| 04 | [04-record-preservation](./04-record-preservation/NOTE.md) | 기록 보존 묶음 94c53d6014(user.carrot.clock xattr·백업 제외 5키·timed ClockSync/last_synced_epoch·시작 하한·statsd 1% 회전·carrot-server dashcam xattr) + RouteCount 복구 + identifier API 호환 수정 | `981decf349`, `408c7eaf73` |
| 05 | [05-upload-target](./05-upload-target/NOTE.md) | 기본 업로드 서버 제거 — web-upload/webapp 모두 기본 빈 값, 옛 기본 호스트 3종 무시 | `20d10681a7` |
| 06 | [06-pandad-inline-can](./06-pandad-inline-can/NOTE.md) | pandad CAN Frame 인라인 `[u8;64]+len` (프레임당 Vec 할당 제거) | `1595381256` |
| 07 | [07-loggerd-flush](./07-loggerd-flush/NOTE.md) | loggerd 정상 종료 마지막 부분 배치 1회 flush·200건 상한 시 10ms 대기 생략(daemon.rs는 04와 공유) | `981decf349` |
| 08 | [08-web-prebuilt](./08-web-prebuilt/NOTE.md) | 모던 당근웹 aarch64 프리빌드 갱신(carrot-web sha256 `09d0a9b1…`, release/manifest/selector 갱신, validate ERRORS: NONE) | `63547f23c2` |

## 제외(가져오지 않음)

- `b414bbaeb0`(iOS Neural Engine), `dd7c9eba23`, `601c3e33ea`, `c9491442` — 브리프·선별 결과대로 제외.
- 상류 `ajouatom` 서명 릴리스 JSON(`0c56c370fc`, `c476cf9da2`), 상류 `web_prebuilt`(`8588633c59`, `c949144234`) 복사 안 함.
- `S2b` ONNX, `host_parallax`, `parallax_wire.rs`, `host_release.json`, 젯슨 서명/번들 무변경.

## 검증 요약 (x86_64 호스트, 실제 실행)

| 대상 | 결과 |
|---|---|
| `openpilot-parallax --lib` / `--test golden` | **8 passed** / **3 passed** |
| `openpilot-driving-modeld --lib` | **40 passed, 1 ignored** (S2b/parallax 상수 무변경) |
| `openpilot-kova-control --lib` | **87 passed** |
| `openpilot-controlsd kova` 필터 | **10 passed** |
| `openpilot-carrot-server --lib` | **56 passed** (호스트에 ffmpeg dev 없어 임시 스텁으로 빌드, 저장소 무변경) |
| `openpilot-dashcam-upload` | **1 passed** |
| `openpilot-loggerd --lib` | **12 passed** |
| `openpilot-timed --lib` | **3 passed** |
| `openpilot-runtime-launcher --lib` | **7 passed** |
| `openpilot-statsd --lib` | **3 passed** |
| `openpilot-pandad` | **5 passed** |
| `openpilot-web-upload --lib` | **16 passed** |
| `openpilot-carrot-recovery --lib` | 27 passed, 11 failed, 3 ignored — 실패는 샌드박스 git/PTY 환경 제약(수정 모듈 컴파일 통과) |
| webapp `carrot-platform --lib` | 96 passed, 1 failed — 실패는 기존 `/proc/1/comm` 환경 시험(수정 dashcam/backup 시험 통과) |
| webapp `carrot-web upload::` | **23 passed** |
| webapp `carrot-web --lib` 전체 | 330 passed, 10 failed — 모두 샌드박스 pty/proc/python 경로 환경 시험 |
| webapp 프리빌드 검증 `validate-0103.py` | **ERRORS: NONE** |

- ARM64 프리빌드 CI: workflow `Rust prebuild ARM64`, run https://github.com/2020K9/carrotpilot/actions/runs/53190355420 (head `408c7eaf73`) → **completed / success** (2027-01-02 05:20 KST). 첫 실행 53188987970은 bootlog `identifier` 3→2인자 컴파일 오류로 실패, `408c7eaf73`에서 수정.
- 게시 릴리스: **`rust-prebuilt-408c7eaf73b4`** — "Rust prebuilt 408c7eaf73b4 (20.8-carrot-k9)", prerelease, target `408c7eaf73b4e44d52e7cc6a3d7fde9f20a124bd`, **에셋 91개**, 총 204,839,640B. https://github.com/2020K9/carrotpilot/releases/tag/rust-prebuilt-408c7eaf73b4

## 롤백 방법

1. **코드 되돌리기**: `git revert 408c7eaf73 63547f23c2 1595381256 981decf349 20d10681a7 0cd7f59f64 5cfc3168d3 deb03ea11b` (역순 적용) 또는 `git checkout 8e3371fdc56aa853a002c9cb6719fbf4d26088e1 -- <영역 경로>`로 base 파일 복원.
2. **영역별**: 각 `NOTE.md`의 되돌리기 절과 `before/` 원본 사용.
3. **기기 롤백**: 직전 릴리스 `rust-prebuilt-8e3371fdc56a`(에셋 91개)가 GitHub Releases에 남아 있어 이전 프리빌드로 복귀 가능. 새 릴리스는 `rust-prebuilt-408c7eaf73b4`(에셋 91개, 204,839,640B). `rust` 브랜치를 base로 강제 되돌리는 대신 revert 커밋을 권장(이력 보존·CI 재빌드).
