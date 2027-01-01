# 08 모던 당근웹 aarch64 프리빌드 갱신

- 커밋: `63547f23c2` (코드 소스 `15953812567cd8179aeb466f03bd00094ee21c75`)
- 변경: `openpilot/selfdrive/carrot/web_prebuilt/aarch64/` 5파일
  - `package/carrot-web`: 19,178,968B → **19,152,264B**, sha256 `09d0a9b1bbb7b8c77263fc8c988fbd7c53783af74659b030de3df212f341ff57` (ARM aarch64 PIE, glibc 2.39, `CARROT_WEB_BUILD_ID=1595381256…-aarch64-candidate`)
  - `package/manifest.json`: build_id/server_build_id/openpilot_commit, `source_groups_sha256[openpilot/selfdrive/carrot/webapp/**]`, `files_sha256` 85파일, `abi.programs.carrot-web` 재계산. 정적 자산(`package/static`)은 웹 소스 변경이 없어 기존 파일 유지(전 파일 재해시).
  - `release.json`: format 2, source `15953812567cd8179aeb466f03bd00094ee21c75`, manifest_sha256 `570e23e06085a8a3bb03e25aeec341950787a5d08f3d441f0fc8ad0abb5bd903`, tree_sha256 `3f933a22626c34d5293c315385fb51b9da4df6a7db6f29d153c0f9ccc17b9733`, archive_sha256 `ef03cfcc95caed3f5d3ba8d3eca5c965411da6e3bdd4201551c052af554966fc`.
  - `selector.sha256`, `build-id` 갱신.
- 검증: `validate-0103.py` → **ERRORS: NONE**.
- 대용량 바이너리(`package/carrot-web`, 정적 자산)는 중복 보관하지 않고 해시·매니페스트만 기록. 이전 값은 `before/`, 새 값은 `after/`.
- 되돌리기: `git revert 63547f23c2` 또는 이전 릴리스 `rust-prebuilt-8e3371fdc56a`(91자산, 롤백용 GitHub Releases에 유지) 사용. 새 ARM64 프리빌드 릴리스는 `rust-prebuilt-408c7eaf73b4`(CMake/CI 성공, 에셋 91개, 204,839,640B). `before/`의 release/manifest/selector/build-id와 git 이전 커밋의 `package/carrot-web`(sha256 위 base)으로 복원 가능.
