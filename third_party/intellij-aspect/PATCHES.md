# Patches applied to the vendored intellij-aspect

Upstream: https://github.com/JetBrains/intellij-aspect @ `7a2dc9bdd3f75f135b1a79695fb8685f2fdb6362` (see PROVENANCE.md).
DESIGN.md D9 allows exactly **one** patch. Every other file copied from IA is byte-identical to upstream.

## P1 (D9): write target info as JSON instead of text proto

File: `common/ide_info.bzl` (function `_write_info_file`).
Reason: the plugin runs as WASM with a dependency policy of `serde_json` only (DESIGN.md §2.2); parsing protobuf
text format would need a hand-written parser. `json.encode` accepts exactly the value kinds that `proto.encode_text`
accepts here (struct, list, dict, string, int, bool), so the information content is unchanged; field names stay the
`ide_info.proto` snake_case names (`gd_sync::info` mirrors them). Enum values were already ints (`encode_enum`).
Output: one JSON object per `*.intellij-info.txt` (single line, no trailing newline). The file name is unchanged.
The patch also adds the `# Modified by gleisdreieck contributors, 2026: …` line below the license header that
DESIGN.md §7 (Apache-2.0 §4(b)) requires on modified copies; it is a comment and does not change behaviour.

```diff
--- common/ide_info.bzl	(upstream 7a2dc9bd)
+++ common/ide_info.bzl	(gleisdreieck)
@@ -11,6 +11,8 @@
 # WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 # See the License for the specific language governing permissions and
 # limitations under the License.
+#
+# Modified by gleisdreieck contributors, 2026: _write_info_file writes json.encode instead of proto.encode_text.
 
 load(":artifact_location.bzl", "artifact_location")
 load(":common.bzl", "intellij_common")
@@ -68,7 +70,7 @@
     file_name = "%s.%s.intellij-info.txt" % (_target_hash(key, ctx), short_file_name)
 
     file = ctx.actions.declare_file(file_name)
-    ctx.actions.write(file, proto.encode_text(struct(**info)))
+    ctx.actions.write(file, json.encode(struct(**info)))
 
     return file
 
```

Verified live (fixtures/recorded/VERIFICATION.md, "Aspect smoke"): Bazel 7.5.0, 8.2.0 and 9.3.3 on
`fixtures/ws-minimal`, and Bazel 8.2.0 on a Java workspace (java_common/java_provider/jvm_target_info/
java_toolchain_info modules) — every produced info file is valid JSON.

## Not patches (deployment-time transformations)

Load rewriting (`//common:x.bzl` → `//.bazelbsp/common:x.bzl`, rule-set repos → canonical names, builtin loads
removed with constant injection, platforms/scala constants) is **not** applied to these files; it happens when the
aspect is materialised into a workspace (`gd_sync::aspect::materialize`, WP8a; hand port for the smoke test in
`scripts/aspect-smoke.sh`), exactly as IA `sdk/lib/deploy.kt` does with `archive_ide.zip`.
