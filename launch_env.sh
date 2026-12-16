#!/usr/bin/env bash

export OMP_NUM_THREADS=1
export MKL_NUM_THREADS=1
export NUMEXPR_NUM_THREADS=1
export OPENBLAS_NUM_THREADS=1
export VECLIB_MAXIMUM_THREADS=1

# models get lower priority than ui
# - ui is ~5ms
# - modeld is 20ms
# - DM is 10ms
# in order to run ui at 60fps (16.67ms), we need to allow
# it to preempt the model workloads. we have enough
# headroom for this until ui is moved to the CPU.
export QCOM_PRIORITY=12

if [ -z "$AGNOS_VERSION" ]; then
  # Keep a legacy device on its current slot until a K9 image is installed.
  if [[ -f /AGNOS && -r /VERSION && $(< /VERSION) == 19.8-carrot-bt1 ]]; then
    export AGNOS_VERSION="19.8-carrot-bt1"
  else
    export AGNOS_VERSION="20.8-carrot-k9"
  fi
fi

export STAGING_ROOT="/data/safe_staging"
