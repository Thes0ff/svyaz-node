package app.svyaz.node

// JVM smoke test; compile with BlePolicy.kt and android.jar on the classpath.
fun main() {
    fun write(size: Int, offset: Int = 0) = writeStatus(offset, size, true, false, true)
    check(write(12) == 0x0d && write(513) == 0x0d)
    check(write(13) == 0 && write(512) == 0 && write(13, 1) == 7)
    check(writeStatus(0, 13, false, false, true) == 3)
    check(writeStatus(0, 13, true, true, true) == 6)
    check(writeStatus(0, 13, true, false, false) == 0x11)
    check(readStatus(0, false) == 2 && readStatus(1, true) == 7 && readStatus(0, true) == 0)
    for (code in 2..4) {
        check(advertRetryMs(code, 0) == 2_000L)
        check(advertRetryMs(code, 2) == 8_000L)
        check(advertRetryMs(code, 3) == null)
    }
    check(advertRetryMs(1, 0) == null && advertRetryMs(5, 0) == null)
    val backoff = PeerBackoff()
    var now = 0L
    for (delay in listOf(15_000L, 30_000L, 60_000L, 120_000L, 120_000L)) {
        check(backoff.fail("a", now) == delay)
        check(backoff.allowed("b", now))
        now += delay
        check(!backoff.allowed("a", now - 1) && backoff.allowed("a", now))
    }
    backoff.reset("a")
    check(backoff.fail("a", now) == 15_000L)
    check(backoff.fail("a", now + 600_000) == 15_000L)
    repeat(64) { backoff.fail(it.toString(), now + 600_000) }
    check(backoff.allowed("a", now + 600_000))
}
