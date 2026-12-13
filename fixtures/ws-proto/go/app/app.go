package app

import "example.com/wsproto/go/tagged"

// Both resolves only when gopls sees the `fixture` configuration.
func Both() string { return tagged.Always() + tagged.FixtureOnly() }
