package main

import (
	"fmt"
	"os"

	"example.com/multilang/go/lib"
)

func main() {
	fmt.Println("Hello, world.", lib.Add(2, 3), os.Args[1:])
}
