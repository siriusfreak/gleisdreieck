# ws-go-mono

A Go monorepo shaped like the reference user's (docs/DESIGN-v4-lsp.md §2.4): bzlmod, rules_go + gazelle `go_deps`,
a module-internal import path that does not match its directory (`nebius.ai/nebo/pkg/util` lives in `libs/util`,
so `go list` cannot resolve it), an external `go_repository` (`github.com/google/go-cmp`), and a package that does
not load (`broken/`, outside the project view). Without the packages driver gopls marks both imports red; with the
global `gopackagesdriver` shim and a sync, both resolve (tools/lsp-probe/probes/ws-go-mono.json).
