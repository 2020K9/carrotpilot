# Sourced with root, sdk, store, os_version and LD_LIBRARY_PATH set.
export PATH="$sdk/rust/bin:$sdk/capnp/usr/bin:$PATH"
export CARGO_HOME=$store/cargo-home CARGO_TARGET_DIR=$store/target CARGO_INCREMENTAL=0
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_DEBUG=0
export OPENPILOT_BUILD_STORE=$store
export CC=/usr/bin/gcc CXX=$root/rust/tools/device_cxx.sh AR=/usr/bin/ar RANLIB=/usr/bin/ranlib
# Collect more often; generated code does not change.
export CXXFLAGS='--param ggc-min-expand=20 --param ggc-min-heapsize=32768'
export HOST_CC=$CC HOST_CXX=$CXX HOST_AR=$AR HOST_RANLIB=$RANLIB
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=/usr/bin/aarch64-linux-gnu-gcc-13
case "$os_version" in
  20.8-carrot-k9)
    export LIBCLANG_PATH=/usr/lib/llvm-20/lib
    [[ -e $LIBCLANG_PATH/libclang.so && -x $CC && -x /usr/bin/g++ &&
       -x $CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER ]] || return 1
    ;;
  *) export LIBCLANG_PATH=/usr/lib/llvm-18/lib ;;
esac
export OPENPILOT_CAPNP=$sdk/capnp/usr/bin/capnp
export FFMPEG_DIR=$sdk/ffmpeg STARTUP_UI_RAYLIB_ROOT=$sdk/raylib OPENPILOT_ORT_ROOT=$sdk/ort
export ENCODER_LIBYUV_LIB=$sdk/libyuv/lib LOCATIOND_EIGEN_INCLUDE=$sdk/eigen PARAMSD_EIGEN_INCLUDE=$sdk/eigen
export OPENPILOT_OPENCV_ROOT=$sdk/opencv OPENPILOT_WEBCAM_OPENCV_ROOT=$sdk/opencv
link_dirs=("$sdk/capnp/usr/lib/aarch64-linux-gnu" "$sdk/ffmpeg/lib" "$sdk/opencv/install/lib")
LD_LIBRARY_PATH="$(IFS=:; echo "${link_dirs[*]}"):$LD_LIBRARY_PATH"
RUSTFLAGS=
for directory in "${link_dirs[@]}"; do
  RUSTFLAGS+=" -C link-arg=-Wl,-rpath-link,$directory"
done
export RUSTFLAGS
