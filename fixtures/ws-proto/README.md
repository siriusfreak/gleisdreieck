# ws-proto

Fixture of docs/DESIGN-v4-lsp.md M-A (WP40): generated JVM code and the recorded Bazel configuration, checked against
real language servers with `tools/lsp-probe/run.sh` (probes in `tools/lsp-probe/probes/ws-proto*.json`).
`.bazelversion` pins 8.2.0; needs the network on a cold cache (BCR, Maven, Go SDK) and builds protoc and the grpc
plugins from source on the first sync.

| Package | What |
|---|---|
| `proto/` | `proto_library` → `java_proto_library`, `java_grpc_library` (grpc-java), `kt_jvm_grpc_library` (grpc-kotlin); `--proto_toolchain_for_java` points the Java runtime at Maven |
| `java/` | Java client of the generated message and stub |
| `kotlin/` | Kotlin client of the generated message and coroutine stub; `@Serializable` with kotlinx-serialization's compiler plugin from Maven (`//tools:serialization_plugin`) |
| `mixed/` | mixed Kotlin + Java module (Java 21 switch patterns: the language level comes from `--java_language_version=21`) |
| `apt/` | AutoValue annotation processing ("Build generated sources") |
| `go/` | a `//go:build fixture` file, enabled by the project view's `build_flags` (`--@rules_go//go/config:tags=fixture`) |
| `tools/` | Kotlin toolchain with `api_version = "1.9"`, `language_version = "2.1"`; the serialization plugin |

Two `rules_jvm_external` repositories: `maven` and `maven_tc` (other guava, the protobuf/grpc runtimes as downloaded
jars: grpc-java's module overrides `@maven//:io_grpc_*` and protobuf-java with targets built from source).
