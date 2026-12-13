//go:build fixture

package tagged

// FixtureOnly exists only with --@rules_go//go/config:tags=fixture (the project view's build_flags).
func FixtureOnly() string { return "fixture" }
