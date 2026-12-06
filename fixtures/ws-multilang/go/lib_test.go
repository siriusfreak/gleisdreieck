package lib

import "testing"

func TestAdd(t *testing.T) {
	t.Run("small", func(t *testing.T) {
		if Add(1, 2) != 3 {
			t.Error("1+2")
		}
	})
	t.Run("big one", func(t *testing.T) {
		if Add(1000, 2000) != 3000 {
			t.Error("1000+2000")
		}
	})
}

func TestOther(t *testing.T) {
	t.Log("log from TestOther")
}
