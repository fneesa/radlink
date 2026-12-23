package io.github.fneesa.radlink

import android.Manifest.permission.RECORD_AUDIO
import android.content.Context
import android.content.pm.PackageManager.PERMISSION_GRANTED
import android.media.AudioAttributes
import android.media.AudioManager
import android.media.MediaRecorder
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.core.content.ContextCompat
import androidx.media.AudioAttributesCompat
import androidx.media.AudioFocusRequestCompat
import androidx.media.AudioManagerCompat
import io.livekit.android.AudioOptions
import io.livekit.android.AudioType
import io.livekit.android.ConnectOptions
import io.livekit.android.LiveKit
import io.livekit.android.LiveKitOverrides
import io.livekit.android.RoomOptions
import io.livekit.android.audio.NoAudioHandler
import io.livekit.android.events.RoomEvent
import io.livekit.android.events.collect
import io.livekit.android.room.Room
import io.livekit.android.room.network.ReconnectContext
import io.livekit.android.room.network.ReconnectPolicy
import io.livekit.android.room.participant.AudioTrackPublishDefaults
import io.livekit.android.room.track.LocalTrackPublication
import io.livekit.android.room.track.RemoteAudioTrack
import io.livekit.android.room.track.Track
import io.livekit.android.util.flow
import java.nio.ByteBuffer
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.time.Duration
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import livekit.org.webrtc.PeerConnectionFactory
import livekit.org.webrtc.audio.JavaAudioDeviceModule
import okhttp3.OkHttpClient

/**
 * The voice connection. All methods and callbacks are on the main thread.
 *
 * Each connection publishes the microphone track once, and it stays muted. Muting alone would keep
 * recording, so the recorder itself is switched on and off as well. (Do not stop the stream with the
 * parameters of its sender: WebRTC sometimes does not start it again, and then nobody hears the
 * speaker.)
 *
 * Calls into WebRTC wait for its threads, on small devices for seconds while the recorder starts.
 * They run in order on a thread of their own: the main thread has to renew the floor meanwhile.
 *
 * The app stays in the normal audio mode instead of the call mode: it would otherwise disturb
 * music and calls for as long as it runs. Android then chooses the output by itself.
 */
class Voice(
    private val context: Context,
    private val joined: (Boolean) -> Unit,
    private val microphone: (Boolean) -> Unit,
    private val options: ConnectOptions = ConnectOptions(),
    private val http: OkHttpClient? = null,
) {
    private companion object {
        const val JOIN_MS = 15_000L
        const val OPEN_MS = 1_500L
        const val CLOSE_MS = 10_000L

        /** So long after publishing, an offer is more likely lost than slow. */
        const val SEND_MS = 4_000L
    }

    /** For tests: change what is recorded, and look at what is played. */
    @Volatile var recording: ((ByteBuffer) -> Unit)? = null
    @Volatile var playing: ((ByteArray) -> Unit)? = null

    /** The last failure, for the support screen. */
    var problem: String? = null
        private set

    private val main = Handler(Looper.getMainLooper())
    private val slow = Executors.newSingleThreadExecutor()
    private val slowly = slow.asCoroutineDispatcher()
    private val scope = CoroutineScope(Dispatchers.Main + SupervisorJob())

    /** True from [open] until the first recorded sound. */
    @Volatile private var opening = false

    /**
     * A broken connection ends, and the app makes a new one. LiveKit 2.32.0 crashes if it is told to
     * disconnect while it tries to go on with the old one: it then gives the addresses of the server
     * to a connection that was already freed. The app has to disconnect at any time, for example
     * because its own connection to the voice server came back first.
     */
    private object NoReconnect : ReconnectPolicy {
        override fun getNextRetryDelay(context: ReconnectContext): Duration? = null
    }

    private class Target(val group: String, val url: String, val token: String, val speak: Boolean)

    /** The room this device should be in. */
    private var target: Target? = null

    /** Brings the connection to [target]. */
    private var work: Job? = null

    /** The connection to [target] was made. Events before that belong to an earlier one. */
    private var ready = false
    private var answered = false
    @Volatile private var line: Line? = null
    @Volatile private var heard: String? = null
    private var isOpen = false

    /** Counts openings and closings, so that a late opening cannot switch the recorder on again. */
    private val recorder = Any()
    private var turns = 0
    @Volatile private var mine: LocalTrackPublication? = null

    /**
     * One connection, never used again. LiveKit 2.32.0 can still be busy with the end of a
     * connection after disconnect() has returned, and would then close the next one of the same Room.
     */
    private inner class Line {
        val sound: JavaAudioDeviceModule = JavaAudioDeviceModule.builder(context)
            .setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
            .setUseHardwareAcousticEchoCanceler(Build.VERSION.SDK_INT >= 29)
            .setUseHardwareNoiseSuppressor(Build.VERSION.SDK_INT >= 29)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build(),
            )
            .setAudioBufferCallback { buffer, _, _, _, bytesRead, time ->
                if (bytesRead <= 0) {
                    // The recorder is off. Without a pause WebRTC asks for silence as fast as it can,
                    // which keeps two processor cores busy.
                    Thread.sleep(10)
                } else {
                    recording?.invoke(buffer)
                    if (opening) {
                        opening = false
                        main.post { opened(true) }
                    }
                }
                time
            }
            .setPlaybackSamplesReadyCallback { playing?.invoke(it.data) }
            .createAudioDeviceModule()
            .apply {
                setAudioRecordEnabled(false)
                setSpeakerMute(true)
            }

        val room: Room = LiveKit.create(
            context,
            RoomOptions(
                audioTrackPublishDefaults = AudioTrackPublishDefaults(audioBitrate = 24_000),
                reconnectPolicy = NoReconnect,
            ),
            LiveKitOverrides(
                okHttpClient = http,
                // WebRTC has one monitor for the whole app, which reports changes of the network even to
                // connections that are just being closed, and then crashes. LiveKit watches the
                // network by itself, and WebRTC still looks for new addresses every two seconds.
                peerConnectionFactoryOptions = PeerConnectionFactory.Options().apply { disableNetworkMonitor = true },
                audioOptions = AudioOptions(
                    audioOutputType = AudioType.MediaAudioType(),
                    audioHandler = NoAudioHandler(),
                    audioDeviceModule = sound,
                    disableAudioPrewarming = true,
                ),
            ),
        )

        private var events: Job? = null

        /** On the main thread. */
        fun watch() {
            events = scope.launch(start = CoroutineStart.UNDISPATCHED) {
                room.events.collect { e ->
                    when (e) {
                        is RoomEvent.TrackSubscribed -> slow.execute { volumes() }
                        is RoomEvent.Disconnected -> if (ready) {
                            problem = "voice connection ended: ${e.reason}"
                            joined(false)
                        }
                        else -> {}
                    }
                }
            }
        }

        /** Blocks. */
        fun end() {
            events?.cancel()
            room.disconnect()
            if (!closed()) {
                // Rather keep the memory than crash.
                Log.w("RADLINK", "voice: the old connection does not end")
                return
            }
            room.release()
            sound.release()
        }

        /**
         * Waits until the connection is closed. LiveKit 2.32.0 returns from disconnect() at once if
         * another of its threads is just closing it, for example because the server was faster.
         * release() would then free WebRTC under an open connection, which crashes the app.
         * Only a closed connection has no statistics.
         */
        private fun closed(): Boolean {
            val end = SystemClock.uptimeMillis() + CLOSE_MS
            while (SystemClock.uptimeMillis() < end) {
                val answer = ArrayBlockingQueue<Boolean>(1)
                room.getPublisherRTCStats { answer.offer(it.statsMap.isEmpty()) }
                if (answer.poll(1, TimeUnit.SECONDS) == true) return true
                Thread.sleep(20)
            }
            return false
        }
    }

    fun join(group: String, url: String, token: String, speak: Boolean) {
        val t = target
        if (t != null && t.group == group && t.url == url && t.speak == speak) {
            // The connection is still being made. Starting again would never end on a slow network.
            if (!ready && work?.isActive == true) return
            if (ready && line?.room?.state == Room.State.CONNECTED) {
                joined(true)
                return
            }
        }
        change(Target(group, url, token, speak))
    }

    fun leave() = change(null)

    private fun change(to: Target?) {
        close()
        target = to
        ready = false
        mine = null
        if (work?.isActive != true) work = scope.launch { follow() }
    }

    /**
     * One change after the other. Another group or leaving waits until a connection that is being
     * made stands or has failed: LiveKit 2.32.0 crashes if it is told to disconnect while the
     * server still sends it addresses. Only [JOIN_MS] ends an attempt early, long after that.
     */
    private suspend fun follow() {
        do {
            val t = target
            hangUp()
            if (t == null || t !== target) continue
            val failed = try {
                when {
                    !t.url.startsWith("wss://") && !BuildConfig.DEBUG -> "the address of the voice server is not secure"
                    connect(t) -> null
                    answered -> "the voice cannot pass: are the voice ports of the server open?"
                    else -> "the voice server does not answer"
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                e.message ?: e.toString()
            }
            // It may have ended while the rest was being prepared, when nobody listened for that yet.
            val error = failed ?: if (line?.room?.state == Room.State.CONNECTED) null else "the voice connection ended"
            if (t !== target) continue
            problem = error
            if (error != null) {
                Log.w("RADLINK", "voice: $error")
                hangUp()
                if (t !== target) continue
            }
            ready = error == null
            joined(ready)
        } while (t !== target)
    }

    private suspend fun hangUp() {
        val l = line ?: return
        line = null
        withContext(slowly) { l.end() }
    }

    private suspend fun connect(t: Target): Boolean {
        val first = withTimeoutOrNull(JOIN_MS) { enter(t, SEND_MS) }
        if (first != false || t !== target) return first == true
        Log.w("RADLINK", "voice: the offer was lost, once more")
        hangUp()
        return withTimeoutOrNull(JOIN_MS) { enter(t, JOIN_MS) } == true
    }

    /** False if everything is connected but the own voice does not reach the server. */
    private suspend fun enter(t: Target, patience: Long): Boolean {
        answered = false
        // Not to be interrupted, or nobody would end it.
        val l = withContext(NonCancellable) { withContext(slowly) { Line() }.also { line = it } }
        l.watch()
        val room = l.room
        // Two connections, because LiveKit 2.32.0 can lose its own offer: a second request cancels
        // the first after it was applied, but before it was sent. That connection then waits for an
        // answer for ever. With two, the server makes the offers for listening, so this can only
        // happen to the connection for the own voice, where [passes] notices it.
        room.connect(t.url, t.token, options.copy(singlePeerConnection = false))
        answered = true
        // LiveKit has only exchanged messages so far. Without this, a blocked port would look like
        // a connection, and people would speak without being heard.
        val state = room::state.flow.first { it == Room.State.CONNECTED || it == Room.State.DISCONNECTED }
        check(state == Room.State.CONNECTED) { "the voice connection ended" }
        if (t.speak) {
            withContext(slowly) { room.localParticipant.publishAudioTrack(room.localParticipant.createAudioTrack("microphone")) }
            if (!passes(room, patience)) return false
            silence(l)
        }
        // A new connection is mute, and [hear] is not called again for somebody who still speaks.
        val now = heard
        withContext(slowly) { volumes() }
        if (now != null && now == heard) l.sound.setSpeakerMute(false)
        return true
    }

    /**
     * Waits until the own voice reaches the server. The new track sends silence for that, because
     * the recorder is off.
     */
    private suspend fun passes(room: Room, patience: Long): Boolean = withTimeoutOrNull(patience) {
        while (!sends(room)) delay(50)
        true
    } ?: false

    private suspend fun sends(room: Room): Boolean = suspendCancellableCoroutine { next ->
        room.getPublisherRTCStats { report ->
            val stats = report.statsMap.values
            val up = stats.any { it.type == "transport" && it.members["dtlsState"] == "connected" }
            val sent = stats.any { it.type == "outbound-rtp" && (it.members["packetsSent"] as? Number ?: 0).toLong() > 0 }
            if (next.isActive) next.resume(up && sent)
        }
    }

    /** Stops the stream until somebody speaks. */
    private suspend fun silence(l: Line) {
        val publication = withContext(slowly) {
            (l.room.localParticipant.getTrackPublication(Track.Source.MICROPHONE) as? LocalTrackPublication)?.also { it.muted = true }
        }
        if (l === line) mine = publication
    }

    fun open() {
        val track = mine
        if (track == null || ContextCompat.checkSelfPermission(context, RECORD_AUDIO) != PERMISSION_GRANTED) {
            problem = "the microphone is not allowed"
            // Not from inside the call that asked for it.
            main.post { microphone(false) }
            return
        }
        isOpen = true
        opening = true
        focus()
        val turn = synchronized(recorder) { ++turns }
        slow.execute {
            track.muted = false
            // Only now. WebRTC ends the whole app if its own start of the recorder fails, for
            // example because another app has the microphone. A recorder that is switched on in a
            // running stream is opened by a thread that can cope with that.
            synchronized(recorder) { if (turn == turns) line?.sound?.setAudioRecordEnabled(true) }
        }
        main.postDelayed(tooLate, OPEN_MS)
    }

    private val tooLate = Runnable {
        problem = "the microphone does not start"
        opened(false)
    }

    private fun opened(ok: Boolean) {
        main.removeCallbacks(tooLate)
        if (!isOpen) return
        if (!ok) close()
        microphone(ok)
    }

    fun close() {
        main.removeCallbacks(tooLate)
        opening = false
        isOpen = false
        // Takes effect at once; the rest only tells the others.
        synchronized(recorder) {
            turns++
            line?.sound?.setAudioRecordEnabled(false)
        }
        mine?.let { slow.execute { it.muted = true } }
        focus()
    }

    /** Plays this device and no other. */
    fun hear(device: String?) {
        heard = device
        val sound = line?.sound
        sound?.setSpeakerMute(true)
        if (device != null) {
            slow.execute {
                volumes()
                main.post { if (heard == device) sound?.setSpeakerMute(false) }
            }
        }
        focus()
    }

    private fun volumes() {
        for ((id, p) in line?.room?.remoteParticipants.orEmpty()) {
            for ((_, track) in p.audioTrackPublications) {
                (track as? RemoteAudioTrack)?.setVolume(if (id.value == heard) 1.0 else 0.0)
            }
        }
    }

    fun release() {
        leave()
        scope.launch {
            work?.join()
            slow.shutdown()
            scope.cancel()
        }
    }

    // ------------------------------------------------ music goes down while someone speaks

    private val audio = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
    private val request = AudioFocusRequestCompat.Builder(AudioManagerCompat.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK)
        .setAudioAttributes(
            AudioAttributesCompat.Builder()
                .setUsage(AudioAttributesCompat.USAGE_MEDIA)
                .setContentType(AudioAttributesCompat.CONTENT_TYPE_SPEECH)
                .build(),
        )
        .setOnAudioFocusChangeListener { }
        .build()
    private var focused = false

    private fun focus() {
        val now = isOpen || heard != null
        if (now == focused) return
        focused = now
        if (now) AudioManagerCompat.requestAudioFocus(audio, request) else AudioManagerCompat.abandonAudioFocusRequest(audio, request)
    }
}
