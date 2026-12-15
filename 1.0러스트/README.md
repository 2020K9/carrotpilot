# 콤마 4 · AGNOS 20.8 Rust 시험 이식

openpilot v1.0이 지정한 OS를 기준으로 기존 K9 Rust 런타임을 별도 작업 디렉터리에 준비한다. 이 폴더를 받는 것만으로 기존 기기의 부팅, 빌드, 주행 설정은 바뀌지 않는다. Autospeed 등 openpilot 1.0 주행 기능은 포함하지 않는다.

## 빌드 호스트에서 사용

전체 rust 이력과 LFS 파일을 갖춘 체크아웃에서 실행한다. Linux ARM64, Git LFS, Docker buildx, 인터넷 연결이 필요하다. 작업 경로는 저장소 밖에 있는 새 경로여야 한다.

```bash
bash 1.0러스트/prepare.sh "$HOME/k9-20.8-trial"
bash 1.0러스트/build.sh "$HOME/k9-20.8-trial"
```

- runtime에는 carrotpilot 0457995d9 기반의 수정 사항이 Git 인덱스에 준비된다. 별도 커밋이나 배포는 하지 않는다. 11개 묶음과 JetLink 전원 처리, V8·T6w5 선택 코드는 유지한다.
- builder는 commaai/agnos-builder 65b6cbf5, 커널 639da26e를 사용한다. ajouatom/agnos-builder f5b3f77e의 USB-PD v2·v3, WCN3990 패치와 무선 서비스 파일을 순서대로 가져온다. 기존 블루투스 활성화 조건과 페어링 경로를 유지한다.
- builder.patch는 블루투스 슬롯 링크, GCC 13, LLVM 20의 libclang, zstd를 포함하도록 변경한다. 이미지 크기는 기존 Carrot 시스템 이미지와 같은 4500 MiB로 지정한다.
- runtime.patch는 전용 버전 20.8-carrot-k9만 허용한다. 기존 19.8 및 공식 20.8 기기에는 적용하지 않는다. Rust 런처와 셸의 기존 OS 설치 경로를 제거하고 백그라운드 업데이트에서 OS 변경을 거부한다.
- build.sh는 builder/output에 boot.img, system.img 및 SHA256SUMS를 생성하도록 구성했다. Rust 바이너리 빌드와 배포용 서명·OTA 매니페스트 생성은 포함하지 않는다. 해시 파일은 전송 검사용이다.

## 검증 상태

소스 기준 패치 적용과 셸 문법을 확인했다. ARM64 이미지 빌드, 11단계 기기 컴파일 및 부팅은 미검증이다. 기존 agnos.json은 19.8을 가리키므로 시험 이미지와 조합하지 않는다. 기기 설치 전 이미지 크기·서명·복구 경로를 확인하고 별도 시험 기기에서 카메라, GPU, 블루투스 재연결, JetLink 전원과 통신, 두 모델 추론, HUD 송출을 검증해야 한다.
