# 콤마 4용 AGNOS 20.8과 K9 Rust

이 브랜치는 openpilot v1.0의 OS 버전을 기준으로 만든 Carrot 이식판이다. Rust 런처와 기기 빌드 코드는 브랜치에 직접 반영했다. 주행 모델, 조향 정책, JetLink 전원 처리와 HUD는 기존 rust 기준을 유지한다. openpilot 1.0의 Autospeed는 포함하지 않는다.

| 설치된 OS | 빌드 및 부팅 정책 |
| --- | --- |
| 19.8-carrot-bt1 | 기존 LLVM 18 환경 유지. 브랜치 변경만으로 OS를 설치하지 않는다. |
| 20.8-carrot-k9 | LLVM 20과 별도 빌드 저장소를 사용한다. |
| 순정 20.8 및 그 외 | 필요한 Carrot 커널과 개발 도구가 보장되지 않아 중단한다. |

Rust 업데이트와 셸 시작 경로에서 이전 AGNOS 자동 설치를 제거했다. 기존 tici/agnos.json은 19.8 전용이므로 새 이미지에 사용하지 않는다. 이 브랜치를 체크아웃해도 OS가 자동으로 바뀌지 않는다.

## 별도 ARM64 빌드 호스트

Linux ARM64, Git LFS, Docker buildx와 네트워크가 필요하다. 전체 Git 이력과 LFS 파일을 받은 깨끗한 체크아웃에서 아래 명령을 실행한다. 콤마에서 실행하지 않는다.

```bash
bash tools/agnos-k9/prepare.sh "$HOME/k9-20.8-build"
bash tools/agnos-k9/build.sh "$HOME/k9-20.8-build"
```

1. prepare.sh가 commaai/agnos-builder 65b6cbf5와 커널 639da26e를 가져온다. ajouatom/agnos-builder f5b3f77e의 USB-PD v2·v3 및 WCN3990 패치를 순서대로 적용하고 블루투스 서비스 파일을 복사한다.
2. builder.patch가 GCC 13, libclang 20, zstd, 블루투스 슬롯 링크와 기존 페어링 설정을 반영한다. 시스템 이미지 크기는 4500 MiB로 지정했다.
3. build.sh가 builder/output에 boot.img와 system.img를 빌드하고 SHA256SUMS를 만든다. 이어서 같은 빌더의 agnos 스테이지에서 현재 HEAD를 대상으로 11개 그룹을 오프라인 컴파일한다. compile-runtime.sh는 88개 실행 파일과 동적 라이브러리 의존성을 확인한다. 컨테이너 내 시험 산출물은 종료 시 제거한다.

아직 ARM64 빌드와 기기 부팅을 검증하지 않았다. 해시 목록은 배포 서명을 대신하지 않는다. 설치 전 기기별 파티션 크기와 복구 경로, 이미지 서명 및 배포 매니페스트를 확인해야 한다. 정차 상태에서 카메라·GPU·블루투스 재연결·JetLink 전원과 통신·모델 추론·HUD 송출을 확인하기 전에는 주행용으로 사용하지 않는다.

## 콤마 4 설치 패키지

빌드와 런타임 검사를 통과하면 package-c4.py가 openpilot v1.0의 5개 펌웨어 이미지와 새 커널·시스템을 builder/output/20.8-carrot-k9 아래에 묶는다. 공식 펌웨어의 원본 해시가 일치하지 않으면 패키지를 만들지 않는다. 빌드 로그의 C4_MANIFEST_SHA256은 기기에서 확인할 별도 기준값이다.

check-bundle.py는 파일과 매니페스트만 읽는다. stage-c4.sh는 명시적으로 실행할 때만 콤마 4의 비활성 슬롯에 쓴다. 기존 버전, 기기 모델, 실행 파일 커밋, 7개 이미지 해시 및 파티션 용량을 확인한다. 기록 후 Rust 업데이터가 다시 해시를 확인한다. 슬롯 활성화와 재부팅은 하지 않는다. 네이티브 업데이터의 --verify는 성공 시 슬롯을 전환하므로 읽기 전용 확인에 쓰지 않는다.
