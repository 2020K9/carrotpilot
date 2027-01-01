# 01 Parallax V4.4.7 로컬 러스트 이식 (rev425)

- 커밋: `deb03ea11b` (상류 `74bd50bd60` carrot-wip `parallax/rev425` 기준)
- 변경 파일: `rust/crates/parallax/data/weights.bin`(3,302,084B → 7,170,096B, 225텐서), `src/head.rs`, `src/context.rs`, `src/lib.rs`, `src/audio.rs`, `tests/golden.json`
- 내용:
  - `tools/pack_weights.py`로 `rev425/heads/parallax_v4.npz`(sha256 `f3114563…8658f5`, zero `motion_mask` 제외 209텐서) + 기존 occ/noo 16텐서 = 225텐서 재포장.
  - `NAME = "V4.4.7"`.
  - `head.rs`: `read_where` stride를 `len/(SALIENCY*SLOTS)=343`로 동적 계산(하드코딩 178 제거), `request_path`(Linear 2×80), `plan_own_speed` 플래그와 8분할 `distance_driven` 적분. `side_new.root.weight`가 있으면 no-window 모드(메인 셀만 128, `strongest` 324, 첫 피크군만 채우고 side/cabin 4군은 0).
  - `context.rs`: rev425 후진/역방향 램프 거리 clamp, signed distance, PoseBank/History/Places 정리 이식.
  - `tests/golden.json`은 rev425 Python 참조 + 기존 noo 섹션 유지, `audio` 기대값 갱신.
- 안전 확인: `S2b` ONNX, `host_parallax`, `parallax_wire.rs`, `host_release.json`, 젯슨 서명/번들 무변경. `openpilot-driving-modeld`의 `VISION 18452..22040`/hidden 2066..18450 상수 그대로.
- 검증: `cargo test -p openpilot-parallax --lib` **8 passed**, `--test golden` **3 passed**(127.87s), `cargo test -p openpilot-driving-modeld --lib` **40 passed / 1 ignored**.
- 되돌리기: `git revert deb03ea11b` 또는 `before/` 파일 복원. `weights.bin` 원본(3,302,084B)은 `before/rust/crates/parallax/data/weights.bin`에 보관.
