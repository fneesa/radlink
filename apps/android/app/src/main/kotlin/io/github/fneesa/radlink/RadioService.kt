package io.github.fneesa.radlink

import android.Manifest.permission.RECORD_AUDIO
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager.PERMISSION_GRANTED
import android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
import android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
import android.media.AudioManager
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.util.Log
import android.view.KeyEvent
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat

/** Keeps RADLINK connected, with the screen on or off. Everything here runs on the main thread. */
class RadioService : Service(), Control.Listener {
    companion object {
        private const val NOTE = 1
        const val REMINDER = 3
        private const val TURN_OFF = "off"

        /** The running service, if there is one. */
        var current: RadioService? = null
            private set

        /** Called after every change. */
        val watchers = mutableSetOf<() -> Unit>()

        /** Asks the person to open the app, because Android does not let it start by itself. */
        fun remind(context: Context) {
            (context.getSystemService(NOTIFICATION_SERVICE) as NotificationManager)
                .notify(REMINDER, attention(context, context.getString(R.string.tap_to_start)))
        }

        fun start(context: Context) {
            val store = Store(context)
            if (!store.joined || !store.on) return
            val running = current
            if (running != null) {
                // An open screen may add the microphone to a service that runs without it.
                running.front()
                return
            }
            val service = Intent(context, RadioService::class.java)
            try {
                // Android ends the app if a service started with startForegroundService is stopped
                // before it is ready, so only the start in the background uses that.
                context.startService(service)
            } catch (_: IllegalStateException) {
                ContextCompat.startForegroundService(context, service)
            }
        }

        private fun changed() = watchers.toList().forEach { it() }
    }

    lateinit var store: Store
        private set
    lateinit var talk: Talk
        private set
    lateinit var ptt: Ptt
        private set
    lateinit var voice: Voice
        private set
    val tones = Tones()

    /** Set when trying again would not help. */
    var refused: Control.Refusal? = null
        private set

    private val main = Handler(Looper.getMainLooper())
    private var control: Control? = null
    private lateinit var audio: AudioManager
    private lateinit var session: MediaSession
    private lateinit var awake: PowerManager.WakeLock
    private lateinit var wifi: WifiManager.WifiLock
    private var shown: String? = null
    private var inCall = false

    override fun onBind(intent: Intent?) = null

    override fun onCreate() {
        super.onCreate()
        store = Store(this)
        audio = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        voice = Voice(this, joined = { ok -> then { talk.room(ok) } }, microphone = { ok -> then { talk.microphone(ok) } })
        talk = Talk(System.currentTimeMillis(), send = { control?.send(it) }, act = ::act)
        store.group?.let { talk.choose(it) }
        ptt = Ptt(press = { then { talk.press() } }, letGo = { then { talk.letGo() } })
        tones.all = store.tones
        current = this
        front()

        // Without these the processor and the Wi-Fi sleep with the screen, and nobody is heard.
        val power = getSystemService(Context.POWER_SERVICE) as PowerManager
        awake = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "radlink:connected")
        @Suppress("DEPRECATION", "WakelockTimeout")
        awake.acquire()
        @Suppress("DEPRECATION")
        wifi = (applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager)
            .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "radlink:connected")
        wifi.acquire()

        session = MediaSession(this, "RADLINK")
        session.setCallback(object : MediaSession.Callback() {
            override fun onMediaButtonEvent(intent: Intent): Boolean {
                @Suppress("DEPRECATION")
                val e = intent.getParcelableExtra<KeyEvent>(Intent.EXTRA_KEY_EVENT) ?: return false
                if (e.keyCode !in HEADSET) return false
                if (e.action == KeyEvent.ACTION_DOWN && e.repeatCount == 0) ptt.headset()
                return true
            }
        })
        session.setPlaybackState(
            PlaybackState.Builder()
                .setActions(PlaybackState.ACTION_PLAY_PAUSE or PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE)
                .setState(PlaybackState.STATE_PLAYING, 0, 1f)
                .build(),
        )
        useButton(store.ptt)

        val connectivity = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        if (Build.VERSION.SDK_INT >= 24) {
            // Only the network in use: mobile data that comes up next to Wi-Fi changes nothing.
            connectivity.registerDefaultNetworkCallback(networks)
        } else {
            val any = NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).build()
            connectivity.registerNetworkCallback(any, networks)
        }

        val token = store.token
        val server = store.server
        if (token == null || server == null) {
            // The phone has lost the key of the token.
            refused(Control.Refusal.REMOVED)
            return
        }
        control = Control(server, token, post = { f -> main.post { f() } }, listener = this).also { it.start() }
        main.postDelayed(second, 1000)
    }

    private val HEADSET = setOf(
        KeyEvent.KEYCODE_HEADSETHOOK,
        KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE,
        KeyEvent.KEYCODE_MEDIA_PLAY,
        KeyEvent.KEYCODE_MEDIA_PAUSE,
    )

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == TURN_OFF) {
            turnOff()
            return START_NOT_STICKY
        }
        front()
        return START_STICKY
    }

    fun turnOff() {
        store.on = false
        stopSelf()
    }

    override fun onDestroy() {
        main.removeCallbacksAndMessages(null)
        ptt.releaseAll()
        control?.stop()
        (getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager).unregisterNetworkCallback(networks)
        receiver?.let { unregisterReceiver(it) }
        voice.release()
        tones.release()
        session.release()
        awake.release()
        wifi.release()
        current = null
        changed()
        super.onDestroy()
    }

    /** Runs [f] and then shows what has changed. */
    private fun then(f: () -> Unit) {
        f()
        if (talk.state != State.Asking && talk.state != State.Speaking) ptt.floorEnded()
        if (talk.group != store.group && talk.group != null) store.group = talk.group
        note()
        changed()
    }

    private fun act(a: Act) {
        when (a) {
            Act.OpenMicrophone -> voice.open()
            Act.CloseMicrophone -> voice.close()
            is Act.Play -> tones.play(a.tone)
            is Act.JoinRoom -> voice.join(a.group, a.url, a.token, a.speak)
            Act.LeaveRoom -> voice.leave()
            is Act.Hear -> voice.hear(a.device)
            Act.Removed -> refused(Control.Refusal.REMOVED)
        }
    }

    private val second = object : Runnable {
        override fun run() {
            main.postDelayed(this, 1000)
            // This app never uses these modes itself, so they belong to a call.
            val call = audio.mode == AudioManager.MODE_IN_CALL || audio.mode == AudioManager.MODE_IN_COMMUNICATION
            then {
                if (call != inCall) {
                    inCall = call
                    talk.phoneCall(call)
                }
                talk.everySecond()
            }
        }
    }

    // ------------------------------------------------------------------- the control connection

    override fun connected() = then { talk.connected() }

    override fun lost() = then { talk.lost() }

    override fun received(text: String) = then { Protocol.parse(text)?.let { talk.incoming(it) } }

    override fun refused(why: Control.Refusal) {
        control?.stop()
        voice.leave()
        refused = why
        if (why == Control.Refusal.REMOVED) store.forget()
        note()
        changed()
        // Said once, with sound; the service has nothing left to do.
        val text = getString(if (why == Control.Refusal.REMOVED) R.string.removed else R.string.outdated)
        (getSystemService(NOTIFICATION_SERVICE) as NotificationManager).notify(NOTE + 1, attention(this, text))
        stopSelf()
    }

    fun choose(group: String) = then { talk.choose(group) }

    private val networks = object : ConnectivityManager.NetworkCallback() {
        private var network: Network? = null

        // Not on the main thread.
        override fun onAvailable(network: Network) {
            main.post {
                if (network == this.network) return@post
                val before = this.network
                this.network = network
                if (before != null || talk.state == State.Offline) control?.again()
            }
        }

        override fun onLost(network: Network) {
            main.post {
                if (this.network != network) return@post
                this.network = null
                control?.again()
            }
        }
    }

    // ----------------------------------------------------------------------------- the button

    private var receiver: BroadcastReceiver? = null

    fun useButton(choice: PttChoice) {
        ptt.choice = choice
        listen()
    }

    /** Listens to the chosen button, or to all known ones while a button is learned. */
    fun listen() {
        receiver?.let { unregisterReceiver(it) }
        receiver = null
        val pairs = (if (ptt.learn != null) Ptt.KNOWN else emptyList()) + ptt.choice
        val filter = IntentFilter()
        pairs.filterIsInstance<PttChoice.Broadcast>().forEach {
            filter.addAction(it.down)
            filter.addAction(it.up)
        }
        if (filter.countActions() > 0) {
            val r = object : BroadcastReceiver() {
                override fun onReceive(context: Context, intent: Intent) {
                    intent.action?.let { ptt.broadcast(it) }
                }
            }
            // Exported, because the software of the maker sends it. Any app could: it can press this
            // button, but the person hears the tone, and the time limit applies.
            ContextCompat.registerReceiver(this, r, filter, ContextCompat.RECEIVER_EXPORTED)
            receiver = r
        }
        session.isActive = ptt.learn != null || ptt.choice == PttChoice.Headset
    }

    // ----------------------------------------------------------------------- the notification

    private fun front() {
        val microphone = ContextCompat.checkSelfPermission(this, RECORD_AUDIO) == PERMISSION_GRANTED
        val types = listOf(FOREGROUND_SERVICE_TYPE_MICROPHONE or FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK, FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        for (type in if (microphone) types else types.drop(1)) {
            try {
                ServiceCompat.startForeground(this, NOTE, notification(text()), type)
                (getSystemService(NOTIFICATION_SERVICE) as NotificationManager).cancel(REMINDER)
                return
            } catch (e: RuntimeException) {
                // Restarted by Android in the background: not allowed to use the microphone.
                Log.w("RADLINK", "foreground: ${e.message}")
            }
        }
        // Not allowed at all. The person has to open the app.
        remind(this)
        stopSelf()
    }

    private fun text(): String = listOfNotNull(stateText(this, talk.state), talk.groups.find { it.id == talk.group }?.name).joinToString(" · ")

    private fun note() {
        val text = text()
        if (text == shown) return
        (getSystemService(NOTIFICATION_SERVICE) as NotificationManager).notify(NOTE, notification(text))
    }

    private fun notification(text: String): Notification {
        shown = text
        val off = PendingIntent.getService(this, 1, Intent(this, RadioService::class.java).setAction(TURN_OFF), PendingIntent.FLAG_IMMUTABLE)
        return NotificationCompat.Builder(this, App.CONNECTION)
            .setSmallIcon(R.drawable.ic_radio)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(text)
            .setContentIntent(open(this))
            .setOngoing(true)
            .setShowWhen(false)
            .addAction(0, getString(R.string.turn_off), off)
            .build()
    }
}

private fun open(context: Context) =
    PendingIntent.getActivity(context, 0, Intent(context, TalkActivity::class.java), PendingIntent.FLAG_IMMUTABLE)

/** A notification that asks the person to open the app. */
fun attention(context: Context, text: String): Notification = NotificationCompat.Builder(context, App.ATTENTION)
    .setSmallIcon(R.drawable.ic_radio)
    .setContentTitle(context.getString(R.string.app_name))
    .setContentText(text)
    .setStyle(NotificationCompat.BigTextStyle().bigText(text))
    .setContentIntent(open(context))
    .setAutoCancel(true)
    .setPriority(NotificationCompat.PRIORITY_HIGH)
    .build()

fun stateText(context: Context, state: State): String = context.getString(
    when (state) {
        State.Offline -> R.string.offline
        State.Connecting -> R.string.connecting
        State.InCall -> R.string.in_call
        else -> R.string.connected
    },
)
