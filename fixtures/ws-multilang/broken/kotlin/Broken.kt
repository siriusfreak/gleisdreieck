package broken

fun value(): Int {
    val s: String = 42
    return s.length + missing()
}
