# 02 코바 램프 가운데 맞춤 2커밋

- 커밋: `5cfc3168d3` (상류 `8ff4056ac2`, `ea2745a027`)
- 변경 파일: `rust/crates/kova-control/src/centering.rs`
- 내용:
  - `outer_line_faint`: `FAINT_OUTER_INNER_PROB=0.6`, `FAINT_OUTER_OUTER_PROB=0.2`, `FAINT_OUTER_WIDTH_MIN=2.8`, `FAINT_OUTER_WIDTH_MAX=3.8` — 굽은 길에서 흐린 바깥선을 확신선으로 처리.
  - `CONFIDENT_OFF_PROB=0.5`, `CUT_RAMP_S=0.5`, `Sample.sure_held: bool` 추가, `lines_sure(sample, was_sure)` 히스테리시스.
  - 바깥선이 끊길 때 즉시 끄지 않고 0.5초 램프다운(`Centering`에 `cut_level/cut_step/cut_side`).
  - 시험 7개 `Sample` 리터럴에 `sure_held: false` 반영, 신규 시험 3개(`a_faint_outer_line_in_a_curve_counts_as_sure`, `the_outer_cut_ramps_down_over_half_a_second`, `both_lines_sure_has_a_hysteresis`).
- 검증: `cargo test -p openpilot-kova-control --lib` **87 passed / 0 failed**, `cargo test -p openpilot-controlsd kova` **10 passed**.
- 되돌리기: `git revert 5cfc3168d3` 또는 `before/.../centering.rs` 복원.
