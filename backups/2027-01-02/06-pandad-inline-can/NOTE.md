# 06 pandad CAN Frame 인라인화 (baff0a86bd)

- 커밋: `1595381256`
- 변경 파일: `rust/crates/pandad/src/can.rs`, `runtime/can_loop.rs`
- 내용: 수신 프레임 `Frame.data: Vec<u8>`을 인라인 `data: [u8;64]` + `len: u8`로 변경(프레임당 힙 할당 제거, CAN FD 64B까지). `payload()` 슬라이스 헬퍼 추가, `Decoder::push`에서 길이>64 안전 차단, 0으로 채운 뒤 유효 길이만 복사. 수동 `Serialize`로 유효 페이로드만 직렬화(기존 Vec 직렬화와 동일 형태). `can_loop.rs`는 `row.set_dat(frame.payload())`.
- 신규 시험 3개: `frames_keep_the_payload_inline_for_can_and_can_fd`(모든 DLC 길이 16종), `partial_headers_and_payloads_are_retained_across_reads`(1바이트씩 헤더/페이로드 분할), `serialized_frame_carries_only_the_valid_payload`.
- 검증: `cargo test -p openpilot-pandad` **5 passed / 0 failed**.
- 되돌리기: `git revert 1595381256` 또는 `before/` 파일 복원.
