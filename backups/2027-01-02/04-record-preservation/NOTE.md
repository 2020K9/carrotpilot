# 04 주행 기록 보존 묶음 (94c53d6014)

- 커밋: `981decf349` (loggerd 정상 종료 flush 포함) + 호환 수정 `408c7eaf73`
- 호환 수정: `identifier(params,key)` 2인자 공개 API를 유지하고 새 `identifier_with_root(params,key,Option<&Path>)`를 추가(bootlog `BootCount` 호출 호환, ARM64 CI E0061 수정). `openpilot-bootlog`·`openpilot-jetlink` all-targets check 통과.
- 반영:
  - **webapp platform**: `dashcam.rs`가 디렉터리 xattr `user.carrot.clock`(21B `"<start> <end>"`, 1704067200≤start<end<2051222400, ≤86400초)을 읽어 경로/세그먼트 시작·끝 보정(파일명·mtime 불변). `params/backup.rs` BACKUP_EXCLUDED에 `RouteCount`, `LastUpdateRouteCount`, `UptimeOnroad`, `UptimeOffroad`, `LastUpdateUptimeOnroad` 5키 추가(기존 연구모드 제외 유지), 시험 갱신. dashcam 시험 `late_clock_correction_updates_route_and_segment_without_renaming_files` 추가.
  - **loggerd**: `route_clock.rs`(신규) — `clocks` 이벤트를 받아 이번 부팅의 monotonic 기준 오프셋을 확인, 추정 오프셋과 10초 이상 차이나거나 보류 세그먼트가 있으면 provisional로 표시하고 `close_segment` 때 `lsetxattr user.carrot.clock`. `writer.rs` — `RouteCount`가 실제 세그먼트 폴더 이름(8hex--10hex--digits, 디렉터리)보다 뒤처지면 최고+1로 복구(`next_route_count`), strict u32 파싱. `daemon.rs`에서 clocks 샘플·회전/종료 시 close_segment 연결. (같은 파일에 d67f479dca 정상 종료 마지막 배치 flush·200건 상한 시 대기 생략 포함 — 07 참고)
  - **timed**: `clock.rs ClockSync` — GPS epoch(±10초) 또는 새 `/run/systemd/timesync/synchronized` 마커로만 오프셋 확정, 10초 이상 스텝 시 해제, 5분마다 `/data/carrot/state/last_synced_epoch` 원자 저장. `wire.rs Gps`에 `valid` 추가·0≤나이≤2초, `runtime.rs`는 `set_time`→`clocks`(valid=system_time_valid && sync.update)→저장→타임존 순서, GPS 날짜 유효 시 10초 대기. `timezone.rs Paths`에 `network_sync`/`last_sync` 경로.
  - **runtime-launcher**: `bootstrap/clock.rs` 하한을 `commit_time`과 저장 epoch 중 큰 값(네트워크 동기 마커가 있으면 저장값 무시)으로, 재확인·교정 후 검사 메시지 갱신.
  - **statsd**: `daemon.rs` — 파일 10,000개면 Connect(`COMMA_CONNECT_ENABLED=1`) 또는 심볼릭 링크 디렉터리는 회전 안 함; 아니면 `<8hex>_<digits>` 일반파일(nlink=1)을 mtime 오래된 순으로 1%(100개) 삭제, 빈 출력은 회전 안 함. 시험 3개 추가.
  - **carrot-server**: `params.rs backup_excluded`에 같은 5키 추가, `dashcam/selectors.rs recording_clock`(xattr 검증) + `dashcam/catalog.rs`가 미디어 end>0일 때만 xattr start/end로 보정(캐시는 미디어 end만).
- 검증: `openpilot-loggerd` **12 passed**, `openpilot-timed` **3 passed**, `openpilot-runtime-launcher` **7 passed**, `openpilot-statsd` **3 passed**, `openpilot-carrot-server --lib` **56 passed**, webapp `carrot-platform` **96 passed / 1 failed**(실패는 기존 `/proc/1/comm` 환경 시험), webapp `carrot-web upload::` **23 passed**.
- 되돌리기: `git revert 408c7eaf73 981decf349` 또는 `before/` 파일 복원(신규 `route_clock.rs`는 삭제).
