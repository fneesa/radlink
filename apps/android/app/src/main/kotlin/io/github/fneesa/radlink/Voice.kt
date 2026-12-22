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
import io.livekit.android.room.participant.AudioTrackPublishDefaults
import io.livekit.android.room.track.LocalAudioTrack
import io.livekit.android.room.track.LocalTrackPublication
import io.livekit.android.room.track.RemoteAudioTrack
import io.livekit.android.room.track.Track
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import livekit.org.webrtc.audio.JavaAudioDeviceModule

/**
 * The voice connection. All methods and callbacks are on the main thread.
 *
 * The microphone track is published once and stays muted. Muting alone would keep recording and
 * encoding, so between transmissions the recorder is off and the stream is stopped as well.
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
) {
    private companion object {
        const val JOIN_MS = 15_000L
        const val OPEN_MS = 1_500L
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

    private val sound = JavaAudioDeviceModule.builder(context)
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
                // The recorder is off. Without a pause WebRTC asks for silence as fast as it can.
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

    private val room = LiveKit.create(
        context,
        RoomOptions(audioTrackPublishDefaults = AudioTrackPublishDefaults(audioBitrate = 24_000)),
        LiveKitOverrides(
            audioOptions = AudioOptions(
                audioOutputType = AudioType.MediaAudioType(),
                audioHandler = NoAudioHandler(),
                audioDeviceModule = sound,
                disableAudioPrewarming = true,
            ),
        ),
    )

    private var job: Job? = null
    private var group: String? = null
    private var speak = false
    @Volatile private var heard: String? = null
    private var isOpen = false

    /** Counts openings and closings, so that a late opening cannot switch the recorder on again. */
    private val recorder = Any()
    private var turns = 0
    @Volatile private var mine: LocalTrackPublication? = null

    init {
        scope.launch {
            room.events.collect { e ->
                when (e) {
                    is RoomEvent.TrackSubscribed -> slow.execute { volumes() }
                    is RoomEvent.Reconnecting -> if (settled()) joined(false)
                    is RoomEvent.Reconnected -> if (settled()) {
                        // LiveKit may have published the track anew, and then it is sending.
                        slow.execute {
                            mine = room.localParticipant.getTrackPublication(Track.Source.MICROPHONE) as? LocalTrackPublication
                            mine?.let { send(it, false) }
                        }
                        joined(true)
                    }
                    is RoomEvent.Disconnected -> if (settled() && room.state == Room.State.DISCONNECTED) {
                        problem = "voice connection ended: ${e.reason}"
                        joined(false)
                    }
                    else -> {}
                }
            }
        }
    }

    /** Events that come while joining or after leaving belong to an earlier connection. */
    private fun settled() = group != null && job?.isActive != true

    fun join(group: String, url: String, token: String, speak: Boolean) {
        if (this.group == group && this.speak == speak && settled() && room.state == Room.State.CONNECTED) {
            joined(true)
            return
        }
        leave()
        this.group = group
        this.speak = speak
        job = scope.launch {
            val error = try {
                when {
                    !url.startsWith("wss://") && !BuildConfig.DEBUG -> "the address of the voice server is not secure"
                    withTimeoutOrNull(JOIN_MS) { enter(url, token) } == null -> "the voice server does not answer"
                    else -> null
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                e.message ?: e.toString()
            }
            job = null
            problem = error
            if (error != null) {
                Log.w("RADLINK", "voice: $error")
                withContext(slowly) { room.disconnect() }
            }
            joined(error == null)
        }
    }

    private suspend fun enter(url: String, token: String) {
        withContext(slowly) { room.disconnect() }
        room.connect(url, token, ConnectOptions())
        if (speak) withContext(slowly) {
            val track = room.localParticipant.createAudioTrack("microphone")
            track.enabled = false
            room.localParticipant.publishAudioTrack(track)
            val publication = room.localParticipant.getTrackPublication(Track.Source.MICROPHONE) as? LocalTrackPublication
            publication?.let { send(it, false) }
            mine = publication
        }
        withContext(slowly) { volumes() }
    }

    private fun send(p: LocalTrackPublication, on: Boolean) {
        (p.track as? LocalAudioTrack)?.let { SendStream.setActive(it, on) }
        p.muted = !on
    }

    fun leave() {
        close()
        job?.cancel()
        job = null
        group = null
        mine = null
        slow.execute { room.disconnect() }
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
            send(track, true)
            // Only now. WebRTC ends the whole app if its own start of the recorder fails, for
            // example because another app has the microphone. A recorder that is switched on in a
            // running stream is opened by a thread that can cope with that.
            synchronized(recorder) { if (turn == turns) sound.setAudioRecordEnabled(true) }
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
            sound.setAudioRecordEnabled(false)
        }
        mine?.let { slow.execute { send(it, false) } }
        focus()
    }

    /** Plays this device and no other. */
    fun hear(device: String?) {
        heard = device
        sound.setSpeakerMute(true)
        if (device != null) {
            slow.execute {
                volumes()
                main.post { if (heard == device) sound.setSpeakerMute(false) }
            }
        }
        focus()
    }

    private fun volumes() {
        for ((id, p) in room.remoteParticipants) {
            for ((_, track) in p.audioTrackPublications) {
                (track as? RemoteAudioTrack)?.setVolume(if (id.value == heard) 1.0 else 0.0)
            }
        }
    }

    fun release() {
        leave()
        scope.cancel()
        slow.execute {
            room.release()
            sound.release()
        }
        slow.shutdown()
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
