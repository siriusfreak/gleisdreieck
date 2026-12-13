package main

import (
	"fmt"

	"github.com/google/go-cmp/cmp"
	"nebius.ai/nebo/pkg/util"
)

func main() { fmt.Println(util.Same(1, 1), cmp.Diff(1, 2)) }
