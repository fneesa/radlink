package io.github.fneesa.radlink

import android.media.AudioManager
import android.media.ToneGenerator

class Tones {
    /** Turns off the sounds that are only a comfort. That nobody hears you is always said. */
    var all = true

    // Null while the sound system has no room for one more; without a tone is better than a crash.
    private var generator: ToneGenerator? = null

    fun play(tone: Tone) {
        if (!all && tone != Tone.WARN) return
        val g = generator ?: runCatching { ToneGenerator(AudioManager.STREAM_MUSIC, 80) }.getOrNull() ?: return
        generator = g
        when (tone) {
            Tone.PERMIT -> g.startTone(ToneGenerator.TONE_PROP_BEEP2, 120)
            Tone.BUSY -> g.startTone(ToneGenerator.TONE_SUP_BUSY, 600)
            Tone.WARN -> g.startTone(ToneGenerator.TONE_SUP_ERROR, 400)
            Tone.ENDED -> g.startTone(ToneGenerator.TONE_PROP_NACK, 300)
        }
    }

    fun release() {
        generator?.release()
        generator = null
    }
}
