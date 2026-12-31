package top.qyvega.hu.media

import android.os.Build
import android.os.SystemClock
import android.widget.FrameLayout
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import top.qyvega.hu.input.InputTestActivity
import top.qyvega.hu.isTestEmulator
import java.io.DataInputStream
import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/** Local decoder exercise. The HP loopback separately verifies Rust, JNI,
 * encryption, capture ordering, recovery and the real virtual-display gate. */
class CodecAndroidTest {
    private val instrument = InstrumentationRegistry.getInstrumentation()

    @Test fun productionCodecSurfacesAndAacEldOutput() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huMedia") == "true")
        assertTrue(isTestEmulator())
        val results = JSONArray()
        ActivityScenario.launch(InputTestActivity::class.java).use { scenario ->
            lateinit var parent: FrameLayout
            scenario.onActivity { activity ->
                parent = FrameLayout(activity)
                activity.setContentView(parent)
            }
            for (name in listOf("full","p3","stripes")) {
                val stripes = if (name == "stripes") 4 else 1
                val units = instrument.context.assets.open("media-$name.bin").use { stream ->
                    val data = DataInputStream(stream.buffered())
                    List(60*stripes) {
                        ByteArray(data.readInt().also { length -> require(length in 1..4_194_304) })
                            .also { data.readFully(it) }
                    }
                }
                lateinit var layer: VideoLayer
                val ready = CountDownLatch(1)
                var direct = false
                val shown = CountDownLatch(1)
                val commits = AtomicInteger()
                val error = AtomicInteger()
                val feed = object : VideoFeed {
                    override fun fill(token: Int, input: ByteBuffer): Int {
                        val frame = units[(token-1) % units.size]
                        input.put(frame)
                        return frame.size
                    }
                    override fun decoded(token: Int, width: Int, height: Int) {
                        if (token % stripes == 0) {
                            val order = IntArray(2 + 2*stripes)
                            order[0] = token / stripes
                            order[1] = height
                            for (i in 0 until stripes) {
                                order[2 + i*2] = i
                                order[3 + i*2] = token - stripes + 1 + i
                            }
                            layer.present(order)
                        }
                    }
                    override fun committed(serial: Int) { commits.incrementAndGet() }
                    override fun retired(token: Int) = error("Unexpected reference-only output")
                }
                scenario.onActivity { activity ->
                    val flags = (if (activity.window.isWideColorGamut) 1 else 0) or (if (name == "full") 0 else 2)
                    layer = VideoLayer(parent,1920,1080,stripes,flags,null,{ message ->
                        when (message.substringBefore(' ')) {
                            "1" -> {
                                direct = message.split(' ')[5] == "1"
                                ready.countDown()
                            }
                            "4" -> if (message.endsWith(" 1")) shown.countDown()
                            "5" -> error.set(message.substringAfter(' ').toInt())
                        }
                    },feed)
                }
                try {
                    assertTrue("$name start",ready.await(5,TimeUnit.SECONDS))
                    assertEquals("$name direct", Build.VERSION.SDK_INT >= 34 && stripes == 1, direct)
                    scenario.onActivity {
                        layer.place(1,intArrayOf(0,0,parent.width,parent.height,0,0,parent.width,parent.height))
                    }
                    val start = SystemClock.elapsedRealtime()
                    var submitted = 0
                    while (SystemClock.elapsedRealtime() - start < 5100) {
                        assertEquals("$name codec",0,error.get())
                        if (submitted - commits.get() < 3 &&
                            (SystemClock.elapsedRealtime()-start)*60 >= submitted*1000L) {
                            repeat(stripes) { row ->
                                val i = submitted * stripes + row
                                layer.decode(i+1, i % units.size == 0, units[i%units.size].size)
                            }
                            submitted++
                        } else SystemClock.sleep(2)
                    }
                    val elapsed = SystemClock.elapsedRealtime() - start
                    assertEquals("$name codec",0,error.get())
                    assertTrue("$name visible",shown.await(1,TimeUnit.SECONDS))
                    assertTrue("$name commits",commits.get()>0)
                    results.put(JSONObject().put("mode",name).put("sampleMs",elapsed)
                        .put("submitted",submitted).put("commits",commits.get()))
                } finally {
                    scenario.onActivity {
                        layer.close()
                        assertTrue("$name hidden", (0 until parent.childCount).none { parent.getChildAt(it).isShown })
                    }
                }
            }
            val silence = byteArrayOf(0, 0x68, 0x34, 0)
            val status = AtomicInteger()
            val playing = CountDownLatch(1)
            AacPlayback(instrument.targetContext, { _, input, _ ->
                input?.put(silence)
                silence.size
            }, { event ->
                if (event.startsWith("5 ")) status.incrementAndGet()
                if (event.startsWith("9 ") && event.split(' ')[5] == "1") playing.countDown()
            }, { status.incrementAndGet() }).use { audio ->
                repeat(150) {
                    audio.submit(-it-1, if (it == 40) PcmClock.SAMPLES else 0, silence.size)
                    SystemClock.sleep(10)
                }
                assertEquals(0,status.get())
                assertTrue(playing.await(2,TimeUnit.SECONDS))
                assertTrue(audio.decoded >= 120)
                assertEquals(1L,audio.silenceFrames)
                scenario.onActivity { assertEquals("video surfaces released", 0, parent.childCount) }
                val report = JSONObject().put("video",results).put("audio",JSONObject()
                    .put("decoded",audio.decoded).put("concealed",audio.silenceFrames))
                instrument.targetContext.filesDir.resolve("benchmark.json").writeText(report.toString())
            }
        }
    }
}
