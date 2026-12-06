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
    JAVA_RUNFILES=bazel-out/darwin_arm64-fastbuild/bin/tests/pass_test.sh.runfiles \
    PATH=$HOME/Library/Caches/bazelisk/downloads/sha256/62d87e071a5bf77420911fde4e8a1da8bf39e683e6f8cb14115bec22c42633c5/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin \
    PYTHON_RUNFILES=bazel-out/darwin_arm64-fastbuild/bin/tests/pass_test.sh.runfiles \
    RUNFILES_DIR=bazel-out/darwin_arm64-fastbuild/bin/tests/pass_test.sh.runfiles \
    RUN_UNDER_RUNFILES=1 \
    TEST_BINARY=tests/pass_test.sh \
    TEST_INFRASTRUCTURE_FAILURE_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.infrastructure_failure \
    TEST_LOGSPLITTER_OUTPUT_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.raw_splitlogs/test.splitlogs \
    TEST_PREMATURE_EXIT_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.exited_prematurely \
    TEST_SIZE=small \
    TEST_SRCDIR=bazel-out/darwin_arm64-fastbuild/bin/tests/pass_test.sh.runfiles \
    TEST_TARGET=//tests:pass_test \
    TEST_TIMEOUT=60 \
    TEST_TMPDIR=_tmp/2d264b82f319f2f545b21be881d8e051 \
    TEST_UNDECLARED_OUTPUTS_ANNOTATIONS=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.outputs_manifest/ANNOTATIONS \
    TEST_UNDECLARED_OUTPUTS_ANNOTATIONS_DIR=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.outputs_manifest \
    TEST_UNDECLARED_OUTPUTS_DIR=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.outputs \
    TEST_UNDECLARED_OUTPUTS_MANIFEST=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.outputs_manifest/MANIFEST \
    TEST_UNUSED_RUNFILES_LOG_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.unused_runfiles_log \
    TEST_WARNINGS_OUTPUT_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.warnings \
    TEST_WORKSPACE=_main \
    TZ=UTC \
    XML_OUTPUT_FILE=bazel-out/darwin_arm64-fastbuild/testlogs/tests/pass_test/test.xml \
  external/bazel_tools/tools/test/test-setup.sh tests/pass_test.sh "$@"