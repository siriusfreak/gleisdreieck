# ws-tc

Fixture of 0.2.2, shaped like a TeamCity-plugin monorepo: Java and Kotlin modules on two **pinned**
`rules_jvm_external` repositories (`maven` with `fetch_sources = True`, `maven_teamcity` without source jars; lock files
`maven_install.json`, `maven_teamcity_install.json`) and libraries outside the project view (`libs/`). It checks that a
plain Sync — no *Build and Sync* — gives Java/Kotlin navigation with real servers: `tools/lsp-probe/run.sh --fixture
ws-tc --servers kotlin-lsp,jdtls,java-analyzer --steps sync` (probes in `tools/lsp-probe/probes/ws-tc.json`).

| Package | What |
|---|---|
| `common/util` | Java on `@maven` guava; uses `//libs/java:text` (outside the view) |
| `common/model` | Kotlin on `@maven` guava and kotlinx-coroutines; used from Java (`plugins/server`) |
| `plugins/server` | Java on `@maven_teamcity` gson and guava (-android); uses the Kotlin module |
| `plugins/agent` | Kotlin on `@maven_teamcity` commons-io; uses both `common` modules and `//libs/kotlin:ids` |
| `libs/java`, `libs/kotlin` | outside `directories:` (with `import_depth: 0`): libraries whose compile jars the sync builds |

`.bazelversion` pins 8.2.0; the first sync needs the network (BCR, Maven). Re-pin after changing artifacts: remove
`lock_file` from `MODULE.bazel`, `bazel run @maven//:pin` / `@maven_teamcity//:pin`, copy the written
`rules_jvm_external++maven+<name>_install.json` files over the lock files, restore `lock_file`.
