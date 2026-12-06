#!/bin/bash
cd $EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/bin/go/binary_/binary.runfiles/_main && \
  exec env \
    -u JAVA_RUNFILES \
    -u RUNFILES_DIR \
    -u RUNFILES_MANIFEST_FILE \
    -u RUNFILES_MANIFEST_ONLY \
    -u TEST_SRCDIR \
    BUILD_WORKING_DIRECTORY=$WORKSPACE \
    BUILD_WORKSPACE_DIRECTORY=$WORKSPACE \
  $EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/bin/go/binary_/binary "$@"