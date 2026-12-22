package io.github.fneesa.radlink;

import io.livekit.android.room.track.LocalAudioTrack;
import livekit.org.webrtc.RtpParameters;
import livekit.org.webrtc.RtpSender;

/**
 * Stops and starts sending without a new negotiation, which would take too long for a button.
 *
 * <p>In Java because LiveKit does not offer the sender to Kotlin code of other modules. If a new
 * version of LiveKit changes this, the build fails instead of the app.
 */
final class SendStream {
    private SendStream() {}

    static void setActive(LocalAudioTrack track, boolean active) {
        RtpSender sender = track.getSender$livekit_android_sdk_release();
        if (sender == null) return;
        try {
            RtpParameters p = sender.getParameters();
            for (RtpParameters.Encoding e : p.encodings) e.active = active;
            sender.setParameters(p);
        } catch (IllegalStateException e) {
            // The connection has just been closed, and the stream with it.
        }
    }
}
