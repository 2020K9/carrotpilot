# 03 내장 상류 디스코드 웹후크 제거

- 커밋: `0cd7f59f64` (상류 `ec73f08251` 이식 + 추가 유출 경로 제거)
- 변경 파일:
  - `rust/crates/carrot-server/src/support_terminal/webhook.rs`: 난독화 기본 웹후크 상수/디코더 제거, 미설정 시 `String::new()`.
  - `rust/crates/dashcam-upload/src/metadata.rs` + 삭제 `build.rs`/`assets/source_defaults.rs`: 빌드 시 생성하던 기본 웹후크 제거, 미설정 시 빈 값.
  - `rust/crates/carrot-server/src/vision_diag/upload.rs` + 삭제 `build.rs`/`assets/vision_diag_defaults.rs`: 같은 기본 웹후크 제거.
  - `rust/crates/carrot-recovery/src/support/transport/webhook.rs`: 하드코딩 base64 기본값 제거.
  - `openpilot/selfdrive/carrot/webapp/crates/server/src/upload/webhook.rs`: 내장 채널/마스크 제거, 환경변수로 사용자가 직접 설정한 디스코드 웹후크만 사용(`address()` env 전용, 비디스코드/미설정은 None). 시험 `only_a_discord_webhook_the_owner_set_is_used`로 미설정→None 확인.
- 원칙: 사용자가 직접 설정한 웹후크는 그대로 동작하고, 미설정 시 제3자 채널로 조용히 보내지 않음.
- 검증: `openpilot-dashcam-upload` **1 passed**, `openpilot-carrot-server` lib **56 passed**(호스트 ffmpeg 스텁 환경), `openpilot-carrot-recovery` 컴파일 통과(전체 시험 27 passed/11 failed/3 ignored — 실패는 샌드박스 git·PTY 환경 제약), webapp `upload::` **23 passed**(포함 `only_a_discord_webhook_the_owner_set_is_used`).
- 되돌리기: `git revert 0cd7f59f64` 또는 `before/` 파일(삭제된 `build.rs`·`assets/*_defaults.rs` 포함) 복원.
