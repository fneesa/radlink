package io.github.fneesa.radlink

import android.Manifest.permission.POST_NOTIFICATIONS
import android.Manifest.permission.RECORD_AUDIO
import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager.PERMISSION_GRANTED
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.SeekBar
import android.widget.TextView
import androidx.core.content.ContextCompat
import com.google.zxing.client.android.Intents
import com.google.zxing.integration.android.IntentIntegrator
import kotlin.concurrent.thread

/** What all screens share. */
abstract class Screen : Activity() {
    protected fun button(id: Int, act: () -> Unit) = findViewById<Button>(id).also { b -> b.setOnClickListener { act() } }
    protected fun text(id: Int): TextView = findViewById(id)
    protected fun View.show(yes: Boolean) { visibility = if (yes) View.VISIBLE else View.GONE }
    protected fun allowed(permission: String) = ContextCompat.checkSelfPermission(this, permission) == PERMISSION_GRANTED

    /** Up and down leave the field, also if the next one is not on the screen yet. */
    protected fun field(id: Int): EditText = findViewById<EditText>(id).also { f ->
        f.setOnKeyListener { _, code, e ->
            val to = when (code) {
                KeyEvent.KEYCODE_DPAD_UP -> f.focusSearch(View.FOCUS_UP)
                KeyEvent.KEYCODE_DPAD_DOWN -> f.focusSearch(View.FOCUS_DOWN)
                else -> null
            }
            to != null && (e.action != KeyEvent.ACTION_DOWN || to.requestFocus())
        }
    }

    /** Not every handheld has every screen of the settings. */
    protected fun open(vararg intents: Intent) {
        for (i in intents) {
            try {
                startActivity(i)
                return
            } catch (_: ActivityNotFoundException) {
            } catch (_: SecurityException) {
            }
        }
    }

    protected fun buttonText(c: PttChoice): String = when (c) {
        PttChoice.Screen -> getString(R.string.ptt_screen_only)
        PttChoice.Headset -> getString(R.string.ptt_headset)
        is PttChoice.Key -> getString(R.string.ptt_key, c.code)
        is PttChoice.Broadcast -> c.down
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        volumeControlStream = AudioManager.STREAM_MUSIC
    }
}

class TalkActivity : Screen() {
    private val update: () -> Unit = ::draw
    private var newVersion: String? = null

    @SuppressLint("ClickableViewAccessibility")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.talk)
        button(R.id.settings) { startActivity(Intent(this, SettingsActivity::class.java)) }
        button(R.id.group) { chooseGroup() }
        button(R.id.notice) { notice()?.second?.invoke() }
        val talk = findViewById<Button>(R.id.talk)
        talk.setOnTouchListener { _, e ->
            when (e.actionMasked) {
                MotionEvent.ACTION_DOWN -> hold(true)
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> hold(false)
            }
            true
        }
        talk.setOnKeyListener { _, code, e ->
            val ok = code == KeyEvent.KEYCODE_DPAD_CENTER || code == KeyEvent.KEYCODE_ENTER
            if (ok) hold(e.action == KeyEvent.ACTION_DOWN)
            ok
        }
        // Reached only by a screen reader, which cannot hold.
        talk.setOnClickListener { service()?.ptt?.toggle() }
    }

    private fun service() = RadioService.current

    private fun hold(down: Boolean) {
        if (service() == null && down) turnOn()
        service()?.ptt?.set(Ptt.SCREEN, down)
    }

    private fun turnOn() {
        Store(this).on = true
        RadioService.start(this)
    }

    override fun onStart() {
        super.onStart()
        if (!Store(this).joined) {
            startActivity(Intent(this, JoinActivity::class.java))
            finish()
            return
        }
        RadioService.watchers += update
        RadioService.start(this)
        ask()
        lookForUpdate()
        draw()
    }

    override fun onStop() {
        RadioService.watchers -= update
        super.onStop()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        // Whatever is held on this screen can no longer be let go here.
        if (!hasFocus) service()?.ptt?.set(Ptt.SCREEN, false)
    }

    private fun ask() {
        if (Build.VERSION.SDK_INT < 23) return
        val wanted = listOfNotNull(RECORD_AUDIO, POST_NOTIFICATIONS.takeIf { Build.VERSION.SDK_INT >= 33 })
        val missing = wanted.filter { !allowed(it) }
        val asked = getPreferences(MODE_PRIVATE)
        // Once by itself; later only if the person taps the notice.
        if (missing.isEmpty() || asked.getBoolean("asked", false)) return
        asked.edit().putBoolean("asked", true).apply()
        requestPermissions(missing.toTypedArray(), 1)
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        // Starting again adds the microphone to the running service.
        RadioService.start(this)
        if (requestCode == 2 && !allowed(RECORD_AUDIO)) {
            // Android does not ask a third time.
            open(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)))
        }
        draw()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val down = event.action == KeyEvent.ACTION_DOWN
        return service()?.ptt?.key(event.keyCode, down) == true || super.dispatchKeyEvent(event)
    }

    private fun chooseGroup() {
        val s = service() ?: return
        val groups = s.talk.groups
        if (groups.isEmpty()) return
        AlertDialog.Builder(this)
            .setTitle(R.string.choose_group)
            .setSingleChoiceItems(groups.map { it.name }.toTypedArray(), groups.indexOfFirst { it.id == s.talk.group }) { d, i ->
                service()?.choose(groups[i].id)
                d.dismiss()
            }
            .show()
    }

    private fun lookForUpdate() {
        val store = Store(this)
        val day = 24 * 3600 * 1000L
        if (BuildConfig.DEBUG || System.currentTimeMillis() - store.updateChecked in 0 until day) return
        thread {
            val found = findUpdate(BuildConfig.VERSION_NAME)
            runOnUiThread {
                // With an update the next start asks again, so the notice does not disappear.
                if (found == null) store.updateChecked = System.currentTimeMillis()
                newVersion = found
                draw()
            }
        }
    }

    /** The one thing that needs the person now, and what a tap does. */
    private fun notice(): Pair<String, () -> Unit>? = when {
        service()?.refused == Control.Refusal.OUTDATED ->
            getString(R.string.outdated) to { open(Intent(Intent.ACTION_VIEW, Uri.parse(RELEASES))) }
        service() == null -> "${getString(R.string.off)}. ${getString(R.string.turn_on)}" to { turnOn() }
        !allowed(RECORD_AUDIO) -> getString(R.string.microphone_missing) to {
            if (Build.VERSION.SDK_INT >= 23) requestPermissions(arrayOf(RECORD_AUDIO), 2)
        }
        newVersion != null -> getString(R.string.update_available, newVersion) to {
            open(Intent(Intent.ACTION_VIEW, Uri.parse(RELEASES)))
        }
        else -> null
    }

    private fun refusalText(why: String?): String? = when (why) {
        null -> null
        "busy" -> getString(R.string.busy)
        "listen_only" -> getString(R.string.listen_only)
        "press_again" -> getString(R.string.press_again)
        "no_voice" -> getString(R.string.no_voice)
        "no_group" -> getString(R.string.no_group)
        "time_limit" -> getString(R.string.time_limit)
        "admin" -> getString(R.string.ended_by_admin)
        else -> getString(R.string.not_heard)
    }

    private fun draw() {
        val s = service()
        if (!Store(this).joined) {
            startActivity(Intent(this, JoinActivity::class.java))
            finish()
            return
        }
        val state = s?.talk?.state ?: State.Offline
        val group = s?.talk?.groups?.find { it.id == s.talk.group }
        val good = state !in listOf(State.Offline, State.Connecting, State.InCall)

        text(R.id.state).text = if (s == null) getString(R.string.off) else (if (good) "● " else "○ ") + stateText(this, state)
        text(R.id.state).setTextColor(getColorOf(if (good) R.color.good else R.color.bad))
        text(R.id.notice).apply {
            val n = notice()
            show(n != null)
            text = n?.first
        }
        text(R.id.group).text = group?.name ?: getString(if (good || state == State.Connecting) R.string.no_group else R.string.offline)
        text(R.id.group).show(s != null)
        val online = s?.talk?.online ?: 0
        // Without a connection the number is only a memory.
        text(R.id.online).text = if (good) resources.getQuantityString(R.plurals.online, online, online) else ""
        text(R.id.speaker).text = when (state) {
            is State.Listening -> "▶ " + getString(R.string.speaking, state.name)
            State.Idle -> refusalText(s?.talk?.refusal) ?: getString(R.string.nobody_speaking)
            else -> ""
        }
        findViewById<Button>(R.id.talk).apply {
            background.level = when (state) { State.Asking -> 1; State.Speaking -> 2; else -> 0 }
            val waiting = state == State.Asking
            text = getString(
                when {
                    waiting -> R.string.wait
                    state == State.Speaking -> R.string.speak_now
                    good && group?.maySpeak == false -> R.string.listen_only
                    else -> R.string.hold_to_talk
                },
            )
            alpha = if (good && group?.maySpeak != false) 1f else 0.6f
        }
    }

    private fun getColorOf(id: Int) = ContextCompat.getColor(this, id)
}

class JoinActivity : Screen() {
    private companion object { const val SCAN = 1 }

    private val result get() = text(R.id.result)
    private lateinit var server: EditText
    private lateinit var code: EditText

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.join)
        server = field(R.id.server)
        code = field(R.id.code)
        val camera = packageManager.hasSystemFeature("android.hardware.camera.any")
        button(R.id.scan) {
            @Suppress("DEPRECATION")
            val scan = IntentIntegrator(this).setDesiredBarcodeFormats(IntentIntegrator.QR_CODE)
                .setPrompt(getString(R.string.scan_prompt)).setBeepEnabled(false).setOrientationLocked(false)
            @Suppress("DEPRECATION")
            startActivityForResult(scan.createScanIntent(), SCAN)
        }.show(camera && Build.VERSION.SDK_INT >= 24)
        button(R.id.join) {
            val link = JoinLink.of(server.text.toString(), code.text.toString(), BuildConfig.DEBUG)
            if (link == null) say(getString(R.string.join_wrong)) else go(link)
        }
        if (savedInstanceState == null) fromLink(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        fromLink(intent)
    }

    /** Only fills in the form: a link on a web page must not move this device to another server. */
    private fun fromLink(intent: Intent) {
        fill(intent.data?.toString() ?: return)
    }

    private fun fill(text: String): JoinLink? {
        val link = JoinLink.parse(text, BuildConfig.DEBUG)
        if (link == null) {
            say(getString(R.string.not_a_code))
        } else {
            server.setText(link.server.removePrefix("https://"))
            code.setText(link.code)
            Store(this).serverName?.let { say(getString(R.string.join_replace, it)) }
        }
        return link
    }

    @Deprecated("The replacement needs another library.")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        val text = data?.getStringExtra(Intents.Scan.RESULT)
        if (requestCode == SCAN && text != null) fill(text)?.let { go(it) }
    }

    private fun say(text: String) { result.text = text }

    private fun go(link: JoinLink) {
        val b = findViewById<Button>(R.id.join)
        b.isEnabled = false
        say(getString(R.string.joining))
        thread {
            val r = join(link)
            runOnUiThread {
                b.isEnabled = true
                r.onSuccess {
                    stopService(Intent(this, RadioService::class.java))
                    Store(this).join(link.server, it)
                    startActivity(Intent(this, TalkActivity::class.java))
                    finish()
                }.onFailure { say(getString(R.string.join_failed, it.message ?: it.toString())) }
            }
        }
    }
}

class ButtonActivity : Screen() {
    private var found: PttChoice? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.button)
        val down = field(R.id.down)
        val up = field(R.id.up)
        button(R.id.use) { found?.let { use(it) } }
        button(R.id.screen_only) { use(PttChoice.Screen) }
        button(R.id.key_service) { open(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS), Intent(Settings.ACTION_SETTINGS)) }
        button(R.id.typed) {
            val names = listOf(down, up).map { it.text.toString().trim() }
            if (names.any { it.isEmpty() || ' ' in it }) {
                text(R.id.found).text = getString(R.string.ptt_type_wrong)
            } else {
                // Not left yet: this way it can be tried at once.
                save(PttChoice.Broadcast(names[0], names[1]))
            }
        }
        RadioService.current?.apply {
            ptt.learn = ::heard
            listen()
        }
        draw()
    }

    /** Not in onDestroy, which can come seconds after the talk screen is back. */
    override fun onPause() {
        if (isFinishing) RadioService.current?.apply {
            ptt.learn = null
            listen()
        }
        super.onPause()
    }

    private fun heard(c: PttChoice) {
        val on = (getSystemService(Context.POWER_SERVICE) as PowerManager).isInteractive
        text(R.id.found).text = getString(R.string.ptt_found, buttonText(c))
        text(R.id.screen_off).show(true)
        if (c != found) text(R.id.screen_off).text = getString(R.string.ptt_off_unknown) + "\n" + getString(R.string.ptt_test)
        if (!on) text(R.id.screen_off).text = getString(R.string.ptt_off_works)
        found = c
        text(R.id.use).show(true)
    }

    private fun save(c: PttChoice) {
        Store(this).ptt = c
        RadioService.current?.useButton(c)
        draw()
    }

    private fun use(c: PttChoice) {
        save(c)
        finish()
    }

    private fun draw() {
        text(R.id.now).text = getString(R.string.ptt_now, buttonText(Store(this).ptt))
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        // While a name is typed, keys are text.
        if (currentFocus is EditText) return super.dispatchKeyEvent(event)
        if (event.keyCode == KeyEvent.KEYCODE_HEADSETHOOK) {
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) heard(PttChoice.Headset)
            return true
        }
        return RadioService.current?.ptt?.key(event.keyCode, event.action == KeyEvent.ACTION_DOWN) == true || super.dispatchKeyEvent(event)
    }
}

class SettingsActivity : Screen() {
    private val update: () -> Unit = ::draw

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.settings)
        val store = Store(this)
        button(R.id.ptt) { startActivity(Intent(this, ButtonActivity::class.java)) }
        findViewById<CheckBox>(R.id.tones).apply {
            isChecked = store.tones
            setOnCheckedChangeListener { _, on ->
                store.tones = on
                RadioService.current?.tones?.all = on
            }
        }
        val audio = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        findViewById<SeekBar>(R.id.volume).apply {
            max = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC)
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(bar: SeekBar, value: Int, byUser: Boolean) {
                    if (byUser) audio.setStreamVolume(AudioManager.STREAM_MUSIC, value, 0)
                }
                override fun onStartTrackingTouch(bar: SeekBar) {}
                override fun onStopTrackingTouch(bar: SeekBar) {}
            })
        }
        button(R.id.battery) {
            @SuppressLint("BatteryLife") // The purpose of this app is to be reachable; it is not on Google Play.
            val one = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.fromParts("package", packageName, null))
            open(one, Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS), Intent(Settings.ACTION_SETTINGS))
        }
        button(R.id.off) {
            RadioService.current?.turnOff()
            finish()
        }
        button(R.id.leave) {
            AlertDialog.Builder(this).setTitle(R.string.leave).setMessage(R.string.leave_text)
                .setPositiveButton(R.string.leave) { _, _ ->
                    store.forget()
                    stopService(Intent(this, RadioService::class.java))
                    // The screen below then finds no token and asks to join.
                    finish()
                }
                .setNegativeButton(android.R.string.cancel, null)
                .show()
        }
    }

    override fun onStart() {
        super.onStart()
        RadioService.watchers += update
        findViewById<SeekBar>(R.id.volume).progress =
            (getSystemService(Context.AUDIO_SERVICE) as AudioManager).getStreamVolume(AudioManager.STREAM_MUSIC)
        draw()
    }

    override fun onStop() {
        RadioService.watchers -= update
        super.onStop()
    }

    private fun draw() {
        val store = Store(this)
        text(R.id.ptt).text = getString(R.string.ptt_button) + ": " + buttonText(store.ptt)
        val power = getSystemService(Context.POWER_SERVICE) as PowerManager
        text(R.id.battery).show(Build.VERSION.SDK_INT >= 23 && !power.isIgnoringBatteryOptimizations(packageName))
        val s = RadioService.current
        text(R.id.off).show(s != null)
        val details = getString(
            R.string.support_text, store.device.orEmpty(), store.serverName.orEmpty(), store.server.orEmpty(),
            if (s == null) getString(R.string.off) else stateText(this, s.talk.state),
            BuildConfig.VERSION_NAME, Build.VERSION.RELEASE, Build.MANUFACTURER + " " + Build.MODEL,
        )
        val problem = s?.voice?.problem?.let { "\n" + getString(R.string.last_problem, it) }.orEmpty()
        if (text(R.id.details).text.toString() != details + problem) text(R.id.details).text = details + problem
    }
}
