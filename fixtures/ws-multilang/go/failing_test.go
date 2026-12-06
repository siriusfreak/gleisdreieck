package lib

import "testing"

func TestFailing(t *testing.T) {
	t.Run("small", func(t *testing.T) {})
	t.Run("big one", func(t *testing.T) {
		if Add(1, 1) != 3 {
			t.Error("deliberate failure")
		}
	})
}

func TestPassing(t *testing.T) {}
