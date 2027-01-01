# 05 기본 업로드 서버 제거 (a8ac2628b8 개선판)

- 커밋: `20d10681a7`
- 변경:
  - `rust/crates/web-upload/src/targets.rs`: `DEFAULT_WEB_UPLOAD_URL = ""`(기존 `lunabox.myqnapcloud.com:18443` → 빈 값), 옛 기본 호스트 3종(`op.wjcloud.kr`, `shind0.synology.me`, `upload.shind0.synology.me`)은 `web_settings`에서 미설정으로 무시(사용자 지정 주소는 유지). 신규 시험 `no_upload_server_is_used_by_default_or_from_an_old_default`.
  - webapp `upload/target.rs`: `DEFAULT_ORIGIN = ""`, `LEGACY_ORIGINS` 3종은 옛 기본값으로 무시. 잘못된 저장값(빈 문자열 표시)은 `stored`로 남겨 교체 가능하게 유지. 신규 시험 `logs_never_go_to_a_legacy_or_builtin_server_by_default`.
  - webapp `upload/service.rs`: 기본 주소가 없으므로 업로드 미리보기 시험은 루프백 대상(`http://127.0.0.1:9`)을 명시적으로 저장한 뒤 실행.
- 이유: 스티어링 업데이트에 따라 상류의 `lunabox` 이관 대신 두 기본값 모두 빈 값(미설정)으로. 직접 설정한 서버만 로그 수신.
- 검증: `cargo test -p openpilot-web-upload --lib` **16 passed**, webapp `cargo test -p carrot-web --offline upload::` **23 passed**.
- 되돌리기: `git revert 20d10681a7` 또는 `before/` 파일 복원.
