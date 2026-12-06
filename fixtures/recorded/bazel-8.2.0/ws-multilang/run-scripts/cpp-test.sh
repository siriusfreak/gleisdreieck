#!/bin/bash
cd $EXEC_ROOT && \
  exec env \
    -u JAVA_RUNFILES \
    -u RUNFILES_DIR \
    -u RUNFILES_MANIFEST_FILE \
    -u RUNFILES_MANIFEST_ONLY \
    -u TEST_SRCDIR \
    BUILD_WORKING_DIRECTORY=$WORKSPACE \
    BUILD_WORKSPACE_DIRECTORY=$WORKSPACE \
    JAVA_RUNFILES=bazel-out/darwin_arm64-fastbuild/bin/cpp/test.runfiles \
    PATH=$HOME/Library/Caches/bazelisk/downloads/sha256/62d87e071a5bf77420911fde4e8a1da8bf39e683e6f8cb14115bec22c42633c5/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin \
    PYTHON_RUNFILES=bazel-out/darwin_arm64-fastbuild/bin/cpp/test.runfiles \
    RUNFILES_DIR=bazel-out/darwin_arm64-fastbuild/bin/cpp/test.runfiles \
    RUN_UNDER_RUNFILES=1 \
    TEST_BINARY=cpp/test \
    TEST_INFRASTRUCTURE_FAILURE_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.infrastructure_failure \
    TEST_LOGSPLITTER_OUTPUT_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.raw_splitlogs/test.splitlogs \
    TEST_PREMATURE_EXIT_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.exited_prematurely \
    TEST_SIZE=small \
    TEST_SRCDIR=bazel-out/darwin_arm64-fastbuild/bin/cpp/test.runfiles \
    TEST_TARGET=//cpp:test \
    TEST_TIMEOUT=60 \
    TEST_TMPDIR=_tmp/b2222f08feb8114ad9e527cfc9816a91 \
    TEST_UNDECLARED_OUTPUTS_ANNOTATIONS=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.outputs_manifest/ANNOTATIONS \
    TEST_UNDECLARED_OUTPUTS_ANNOTATIONS_DIR=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.outputs_manifest \
    TEST_UNDECLARED_OUTPUTS_DIR=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.outputs \
    TEST_UNDECLARED_OUTPUTS_MANIFEST=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.outputs_manifest/MANIFEST \
    TEST_UNUSED_RUNFILES_LOG_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.unused_runfiles_log \
    TEST_WARNINGS_OUTPUT_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.warnings \
    TEST_WORKSPACE=_main \
    TZ=UTC \
    XML_OUTPUT_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/cpp/test/test.xml \
  external/bazel_tools/tools/test/test-setup.sh cpp/test "$@"