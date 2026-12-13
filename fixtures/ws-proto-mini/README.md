# ws-proto-mini

The smallest workspace for the companion aspect `gd_gensrc` (docs/DESIGN-v4-lsp.md WP43): `java_proto_library` and a
genrule-generated `.java` source, with rule versions that work on Bazel 7.5, 8.2 and 9.3:

```
scripts/aspect-smoke.sh --rules JAVA,PROTO --gensrc --version 7.5.0 fixtures/ws-proto-mini
```
