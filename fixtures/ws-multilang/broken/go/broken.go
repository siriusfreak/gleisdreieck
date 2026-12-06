package broken

func Value() int {
	var s string = 42
	return len(s) + missing()
}
