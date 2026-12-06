package com.example.kotlin

fun main(args: Array<String>) {
    println(Lib().greet(args.firstOrNull() ?: "world"))
}
