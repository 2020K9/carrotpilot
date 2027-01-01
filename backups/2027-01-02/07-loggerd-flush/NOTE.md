# 07 loggerd 정상 종료 마지막 배치 flush + 200건 상한 대기 생략 (d67f479dca)

- 포함 커밋: `981decf349` (04와 같은 커밋; `daemon.rs`에 RouteClock hook과 함께 들어감)
- 변경 파일: `rust/crates/loggerd/src/daemon.rs` (04와 동일 파일의 중복 사본)
- 내용:
  - 정상 종료(SIGINT/SIGTERM; SIGPOWER 아님) 시 `subscribers.poll_ready(Duration::ZERO)`로 남은 부분 배치를 한 번 비블로킹으로 비우고 처리 후 종료. 전원 실패(SIGPOWER)는 기존처럼 즉시 종료 버림.
  - 한 소켓에서 200건 상한(`count == 199`)에 닿으면 다음 스캔 대기(10ms 배치)를 생략(`skip_wait = true`)해 뒤처진 reader를 지연시키지 않음.
  - `clocks` 이벤트 처리·회전/종료 시 RouteClock close는 04 기록 보존 참고.
- 검증: `cargo test -p openpilot-loggerd --lib` **12 passed / 0 failed** (daemon 시험은 회전 타이머 포함; 정상 종료 flush 전용 단위시험은 없음 — 코드 경로는 `daemon.rs`에 있고 ARM64 CI 빌드로 컴파일 확인).
- 되돌리기: `git revert 981decf349` 또는 `before/rust/crates/loggerd/src/daemon.rs` 복원(04와 함께 되돌림).
