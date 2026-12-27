package top.qyvega.hu.media

import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import org.junit.Test

class VideoRepliesTest {
    @Test fun immediateFirstEventAndBoundedBatches() {
        val ui = ArrayDeque<Runnable>()
        val delivered = ArrayList<String>()
        val stream = VideoReplies(7, ui::addLast, delivered::add)
        stream.post("2 1 1920 1080")
        // A lone event must not need a timer or another producer event to flush.
        ui.removeFirst().run()
        check(delivered.single() == "7 2 1 1920 1080")
        delivered.clear()
        val messages = List(65) { i -> when (i % 3) {
            0 -> "2 $i 1920 1080"
            1 -> "3 $i"
            else -> "13 $i"
        } }
        messages.forEach(stream::post)
        val jobs = ui.size
        check(jobs == 9)
        // Finishing an older job must not detach a newer, partially full tail.
        ui.removeFirst().run()
        stream.post("13 65")
        check(ui.size == jobs - 1)
        while (ui.isNotEmpty()) ui.removeFirst().run()
        check(delivered.all { it.lines().size <= 8 })
        check(delivered.flatMap { it.lines() } == (messages + "13 65").map { "7 $it" })
    }

    @Test fun barriersAndReload() {
        val ui = ArrayDeque<Runnable>()
        val delivered = ArrayList<String>()
        var epoch = 1
        fun channel(expected: Int) = VideoReplies(5, ui::addLast) {
            if (epoch == expected) delivered.add(it)
        }
        val old = channel(epoch)
        old.post("2 1 640 480")
        old.post("3 1")
        val next = channel(++epoch)
        val messages = listOf("1 1 1 0 0 1 1", "2 1 1920 1080", "4 1 1", "3 1",
            "6 10 16667 600", "13 2", "5 2")
        messages.forEach(next::post)
        old.post("2 2 640 480")
        while (ui.isNotEmpty()) ui.removeFirst().run()
        check(delivered == messages.map { "5 $it" })
    }

    @Test fun concurrentReplies() {
        val ui = LinkedBlockingQueue<Runnable>()
        val seen = ArrayList<Int>()
        val stream = VideoReplies(1, { ui.add(it) }) { block ->
            for (line in block.lines()) seen.add(line.removePrefix("1 13 ").toInt())
        }
        val stop = Runnable {}
        val decoder = thread {
            for (i in 1..4096) stream.post("13 $i")
            ui.put(stop)
        }
        while (true) {
            val next = checkNotNull(ui.poll(5, TimeUnit.SECONDS))
            if (next === stop) break
            next.run()
        }
        decoder.join()
        check(seen == (1..4096).toList() && ui.isEmpty())
    }
}
