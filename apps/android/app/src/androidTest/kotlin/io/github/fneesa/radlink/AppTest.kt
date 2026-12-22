package io.github.fneesa.radlink

import org.junit.Assert.assertFalse
import org.junit.Assume.assumeTrue
import android.app.NotificationManager
import android.Manifest.permission.POST_NOTIFICATIONS
import android.Manifest.permission.RECORD_AUDIO
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.SystemClock
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.EditText
import android.widget.SeekBar
import android.widget.TextView
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import androidx.test.uiautomator.UiDevice
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.PI
import kotlin.math.sin
import kotlin.math.sqrt
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

/** Runs against a real voice server and LiveKit on the computer of the emulator. */
@RunWith(AndroidJUnit4::class)
class AppTest {
    private val test = InstrumentationRegistry.getInstrumentation()
    private val args = InstrumentationRegistry.getArguments()
    private val server = args.getString("server") ?: "http://10.0.2.2:8300"
    private val admin = args.getString("adminToken") ?: "admin-token-aaaaaaaaaaaaaaaaaaaaaaaa"
    private val context: Context = test.targetContext
    private val device = UiDevice.getInstance(test)
    private val http = OkHttpClient()
    private var peer: Peer? = null
    private lateinit var group: String

    // ------------------------------------------------------------------------------ helpers

    private fun api(method: String, path: String, body: JSONObject? = null): String {
        val r = Request.Builder().url(server + path).header("Authorization", "Bearer $admin")
            .method(method, (body?.toString() ?: if (method == "POST") "{}" else null)?.toRequestBody())
            .apply { if (method != "GET") header("Content-Type", "application/json") }
        http.newCall(r.build()).execute().use {
            val text = it.body.string()
            check(it.isSuccessful) { "$method $path: ${it.code} $text" }
            return text
        }
    }

    private fun newDevice(name: String): Pair<String, JoinLink> {
        val body = JSONObject().put("name", name).put("groups", JSONArray().put(group))
        val id = JSONObject(api("POST", "/api/devices", body)).getString("id")
        return id to JoinLink(server, JSONObject(api("POST", "/api/devices/$id/code")).getString("code"))
    }

    private fun <T> onMain(f: () -> T): T {
        var r: Result<T>? = null
        test.runOnMainSync { r = runCatching(f) }
        return r!!.getOrThrow()
    }

    private fun waitFor(what: String, seconds: Int = 15, f: () -> Boolean) {
        val end = SystemClock.uptimeMillis() + seconds * 1000
        while (!onMain(f)) {
            check(SystemClock.uptimeMillis() < end) { "no $what; state ${onMain { RadioService.current?.talk?.state }}, problem ${onMain { RadioService.current?.voice?.problem }}" }
            Thread.sleep(20)
        }
    }

    private fun shell(command: String): String =
        ParcelFileDescriptor.AutoCloseInputStream(test.uiAutomation.executeShellCommand(command)).use { String(it.readBytes()) }

    private fun activity(): Activity? = onMain {
        ActivityLifecycleMonitorRegistry.getInstance().getActivitiesInStage(Stage.RESUMED).firstOrNull()
    }

    private inline fun <reified A : Activity> waitForScreen() = waitFor(A::class.java.simpleName) {
        val a = ActivityLifecycleMonitorRegistry.getInstance().getActivitiesInStage(Stage.RESUMED).firstOrNull()
        a is A && a.hasWindowFocus()
    }

    private fun start() = context.startActivity(Intent(context, TalkActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))

    private fun state() = RadioService.current?.talk?.state
    private fun recording() = (context.getSystemService(Context.AUDIO_SERVICE) as AudioManager).activeRecordingConfigurations.size

    /** The app as it is after joining, in the group and ready. */
    private fun ready(name: String): String {
        val (id, link) = newDevice(name)
        Store(context).join(server, join(link).getOrThrow())
        start()
        waitForScreen<TalkActivity>()
        waitFor("connection", 25) { state() == State.Idle }
        return id
    }

    /** Someone else in the group. */
    private inner class Peer(name: String) : Control.Listener {
        val link = newDevice(name)
        val control = Control(server, join(link.second).getOrThrow().token, post = { f -> onMainLater(f) }, listener = this)
        val voice = onMain { Voice(context, { talk.room(it) }, { talk.microphone(it) }) }
        val talk: Talk = Talk(1, { control.send(it) }) {
            when (it) {
                Act.OpenMicrophone -> voice.open()
                Act.CloseMicrophone -> voice.close()
                is Act.JoinRoom -> voice.join(it.group, it.url, it.token, it.speak)
                Act.LeaveRoom -> voice.leave()
                is Act.Hear -> voice.hear(it.device)
                else -> {}
            }
        }

        init {
            peer = this
            onMain { control.start() }
            waitFor("peer") { talk.state == State.Idle }
        }

        override fun connected() = talk.connected()
        override fun lost() = talk.lost()
        override fun received(text: String) { Protocol.parse(text)?.let { talk.incoming(it) } }
        override fun refused(why: Control.Refusal) {}
        fun end() = onMain {
            control.stop()
            voice.release()
        }
    }

    private fun onMainLater(f: () -> Unit) { Handler(Looper.getMainLooper()).post(f) }

    @Before
    fun setUp() {
        val state = JSONObject(api("GET", "/api/state"))
        for (kind in listOf("devices", "groups")) {
            val list = state.getJSONArray(kind)
            for (i in 0 until list.length()) api("DELETE", "/api/$kind/" + list.getJSONObject(i).getString("id"))
        }
        group = JSONObject(api("POST", "/api/groups", JSONObject().put("name", "Operations"))).getString("id")
        Store(context).forget()
        Store(context).ptt = PttChoice.Screen
        test.uiAutomation.grantRuntimePermission(context.packageName, RECORD_AUDIO)
        if (Build.VERSION.SDK_INT >= 33) test.uiAutomation.grantRuntimePermission(context.packageName, POST_NOTIFICATIONS)
        device.wakeUp()
        shell("wm dismiss-keyguard")
    }

    @After
    fun tearDown() {
        shell("svc wifi enable")
        shell("svc data enable")
        device.wakeUp()
        peer?.end()
        context.stopService(Intent(context, RadioService::class.java))
        while (true) { val a = activity() ?: break; onMain { a.finish() }; Thread.sleep(300) }
    }

    // --------------------------------------------------------------------------------- tests

    @Test
    fun join_with_a_code() {
        val (_, link) = newDevice("Post 3")
        start()
        waitForScreen<JoinActivity>()
        val a = activity()!!
        fun fill(code: String) = onMain {
            a.findViewById<EditText>(R.id.server).setText(server)
            a.findViewById<EditText>(R.id.code).setText(code)
            a.findViewById<View>(R.id.join).performClick()
        }
        fill("AAAA-AAAA")
        waitFor("refusal") { a.findViewById<TextView>(R.id.result).text.contains("wrong") }
        // Typed as it is shown, in small letters.
        fill(link.code.take(4).lowercase() + "-" + link.code.drop(4).lowercase())
        waitForScreen<TalkActivity>()
        waitFor("connection") { state() == State.Idle }
        val t = activity()!!
        assertEquals("Operations", onMain { t.findViewById<TextView>(R.id.group).text.toString() })
        assertEquals("1 online", onMain { t.findViewById<TextView>(R.id.online).text.toString() })
        assertTrue("the token is stored encrypted", Store(context).token != null)
        val raw = context.getSharedPreferences("radlink", Context.MODE_PRIVATE).getString("token", "")!!
        assertTrue(raw.isNotEmpty() && Store(context).token!! !in raw)
    }

    @Test
    fun hold_to_talk_opens_and_closes_the_microphone() {
        ready("Post 3")
        val other = Peer("Dewi")
        Thread.sleep(500)
        assertEquals("nothing is recorded before", 0, recording())
        val at = IntArray(2)
        val button = activity()!!.findViewById<View>(R.id.talk)
        onMain { button.getLocationOnScreen(at) }
        fun touch(action: Int) = test.sendPointerSync(
            MotionEvent.obtain(SystemClock.uptimeMillis(), SystemClock.uptimeMillis(), action, at[0] + button.width / 2f, at[1] + button.height / 2f, 0),
        )
        repeat(3) {
            val t = SystemClock.uptimeMillis()
            touch(MotionEvent.ACTION_DOWN)
            waitFor("permission to speak") { state() == State.Speaking }
            println("RADLINK press to tone: ${SystemClock.uptimeMillis() - t} ms")
            assertEquals(1, recording())
            waitFor("name at the other side") { other.talk.state == State.Listening("Post 3") }
            touch(MotionEvent.ACTION_UP)
            waitFor("end") { state() == State.Idle && other.talk.state == State.Idle }
            waitFor("closed microphone", 2) { recording() == 0 }
        }
    }

    @Test
    fun a_broadcast_button_works_with_the_screen_off() {
        ready("Post 3")
        val other = Peer("Dewi")
        onMain {
            Store(context).ptt = Ptt.KNOWN[1]
            RadioService.current!!.useButton(Ptt.KNOWN[1])
        }
        device.sleep()
        Thread.sleep(2000)
        assertTrue(!device.isScreenOn)
        shell("am broadcast -a com.sonim.intent.action.PTT_KEY_DOWN")
        waitFor("voice with the screen off") { other.talk.state == State.Listening("Post 3") && state() == State.Speaking }
        assertEquals(1, recording())
        shell("am broadcast -a com.sonim.intent.action.PTT_KEY_UP")
        waitFor("end") { other.talk.state == State.Idle && recording() == 0 }
    }

    /** Loudness of what the app plays within a second. */
    private fun loudness(): Double {
        var sum = 0.0
        var n = 0
        val voice = onMain { RadioService.current!!.voice }
        voice.playing = { data ->
            val s = ByteBuffer.wrap(data).order(ByteOrder.nativeOrder()).asShortBuffer()
            while (s.hasRemaining()) { val v = s.get().toDouble(); sum += v * v; n++ }
        }
        Thread.sleep(1000)
        voice.playing = null
        return if (n == 0) 0.0 else sqrt(sum / n)
    }

    @Test
    fun only_the_holder_of_the_floor_is_heard() {
        ready("Post 3")
        val other = Peer("Dewi")
        var i = 0
        other.voice.recording = { b ->
            val s = b.duplicate().order(ByteOrder.nativeOrder()).apply { clear() }.asShortBuffer()
            // Speech-like: noise suppression removes a steady tone.
            while (s.hasRemaining()) { s.put((9000 * sin(2 * PI * 600 * i / 48000.0) * (0.5 + 0.5 * sin(2 * PI * 4 * i / 48000.0))).toInt().toShort()); i++ }
        }
        onMain { other.talk.press() }
        waitFor("the holder") { state() == State.Listening("Dewi") && other.talk.state == State.Speaking }
        Thread.sleep(700)
        val heard = loudness()
        onMain { other.talk.letGo() }
        waitFor("end") { state() == State.Idle }
        Thread.sleep(500)
        // An app that has been tampered with: it sends without the floor.
        onMain { other.voice.open() }
        Thread.sleep(700)
        val without = loudness()
        println("RADLINK heard $heard, without the floor $without")
        assertTrue("heard $heard", heard > 300)
        assertEquals(0.0, without, 1.0)
    }

    @Test
    fun a_lost_network_stops_speaking_and_comes_back_by_itself() {
        ready("Post 3")
        onMain { RadioService.current!!.ptt.set(Ptt.SCREEN, true) }
        waitFor("permission to speak") { state() == State.Speaking }
        val t = SystemClock.uptimeMillis()
        shell("svc wifi disable")
        shell("svc data disable")
        waitFor("closed microphone") { state() != State.Speaking && recording() == 0 }
        println("RADLINK network loss to closed microphone: ${SystemClock.uptimeMillis() - t} ms")
        waitFor("offline", 20) { state() == State.Offline }
        shell("svc wifi enable")
        shell("svc data enable")
        waitFor("connection", 60) { state() == State.Idle }
        assertEquals("a button held all the time does not speak", 0, recording())
    }

    @Test
    fun the_reminder_to_open_the_app_goes_when_it_is_open() {
        // Android 15 reports the start of the phone again when a stopped app is opened.
        assumeTrue(Build.VERSION.SDK_INT >= 34)
        val manager = context.getSystemService(NotificationManager::class.java)
        fun reminder() = manager.activeNotifications.any { it.id == RadioService.REMINDER }
        ready("Post 4")
        onMain { BootReceiver().onReceive(context, Intent(Intent.ACTION_BOOT_COMPLETED)) }
        Thread.sleep(500)
        assertFalse("shown although RADLINK runs", reminder())

        onMain { RadioService.remind(context) }
        waitFor("the reminder") { reminder() }
        onMain { RadioService.start(context) }
        waitFor("no reminder") { !reminder() }
    }

    @Test
    fun an_idle_app_lets_the_processor_rest() {
        ready("Post 3")
        // Once used, so that the recorder has been on and off.
        onMain { RadioService.current!!.ptt.set(Ptt.SCREEN, true) }
        waitFor("permission to speak") { state() == State.Speaking }
        onMain { RadioService.current!!.ptt.set(Ptt.SCREEN, false) }
        Thread.sleep(3000)
        val before = Process.getElapsedCpuTime()
        Thread.sleep(5000)
        val used = Process.getElapsedCpuTime() - before
        println("RADLINK idle: $used ms of processor time in 5 s")
        assertTrue("$used ms of processor time in 5 s", used < 2000)
    }

    @Test
    fun a_removed_device_has_to_join_again() {
        val id = ready("Post 3")
        api("DELETE", "/api/devices/$id")
        waitForScreen<JoinActivity>()
        assertEquals(null, Store(context).token)
        waitFor("end of the service") { RadioService.current == null }
    }

    @Test
    fun everything_is_reachable_with_arrow_keys() {
        ready("Post 3")
        fun walk(): Set<View> {
            val a = activity()!!
            fun all(v: View): List<View> = if (v is ViewGroup) (0 until v.childCount).flatMap { all(v.getChildAt(it)) } else listOf(v)
            val wanted = onMain { all(a.window.decorView).filter { it.isShown && it.isFocusable && it.isEnabled && it.id != View.NO_ID && it.id != R.id.details } }
            val seen = mutableSetOf<View>()
            // Without a touch screen nothing has the focus until the first key.
            test.setInTouchMode(false)
            for (key in listOf(KeyEvent.KEYCODE_DPAD_UP, KeyEvent.KEYCODE_DPAD_DOWN)) {
                repeat(wanted.size + 25) {
                    test.sendKeyDownUpSync(key)
                    onMain { a.currentFocus?.let { seen += it } }
                }
            }
            val missed = wanted.filter { it !in seen }.map { a.resources.getResourceEntryName(it.id) }
            assertEquals("${a.javaClass.simpleName}, not reached", emptyList<String>(), missed)
            return seen
        }
        walk()
        // Holding OK on the big button talks.
        val a = activity()!!
        onMain { a.findViewById<View>(R.id.talk).requestFocus() }
        test.sendKeySync(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_CENTER))
        waitFor("permission to speak") { state() == State.Speaking }
        test.sendKeySync(KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_DPAD_CENTER))
        waitFor("end") { state() == State.Idle }
        for (screen in listOf(SettingsActivity::class.java, ButtonActivity::class.java, JoinActivity::class.java)) {
            onMain { a.startActivity(Intent(a, screen)) }
            waitFor(screen.simpleName) { ActivityLifecycleMonitorRegistry.getInstance().getActivitiesInStage(Stage.RESUMED).firstOrNull()?.let { screen.isInstance(it) && it.hasWindowFocus() } == true }
            walk()
        }
    }

    @Test
    fun a_key_is_learned_and_then_talks() {
        ready("Post 3")
        val a = activity()!!
        onMain { a.startActivity(Intent(a, ButtonActivity::class.java)) }
        waitForScreen<ButtonActivity>()
        test.sendKeyDownUpSync(KeyEvent.KEYCODE_F5)
        val b = activity()!!
        waitFor("the key") { b.findViewById<View>(R.id.use).isShown }
        assertEquals("nobody talks while learning", State.Idle, onMain { state() })
        onMain { b.findViewById<View>(R.id.use).performClick() }
        waitForScreen<TalkActivity>()
        assertEquals(PttChoice.Key(KeyEvent.KEYCODE_F5), Store(context).ptt)
        test.sendKeySync(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_F5))
        waitFor("permission to speak") { state() == State.Speaking }
        test.sendKeySync(KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_F5))
        waitFor("end") { state() == State.Idle }
    }
}
