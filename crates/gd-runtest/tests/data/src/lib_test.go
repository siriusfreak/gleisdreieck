package lib

import "testing"

// func TestCommented(t *testing.T) {}

func TestAdd(t *testing.T) {
	t.Run("small", func(t *testing.T) {
		if Add(1, 1) != 2 {
			t.Fatal("bad")
		}
	})
	t.Run("big one", func(t *testing.T) {
		t.Run("nested.case", func(t *testing.T) {})
	})
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {})
	}
}

func TestOther(t *testing.T) {
	s := `func TestFake(t *testing.T) {}`
	_ = s
}

func Testlower(t *testing.T) {}

func helper(t *testing.T) {}

func (s *Suite) TestMethod(t *testing.T) {}

func BenchmarkAdd(b *testing.B) {}
