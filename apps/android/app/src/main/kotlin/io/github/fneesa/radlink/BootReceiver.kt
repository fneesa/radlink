package io.github.fneesa.radlink

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build

/** Starts RADLINK with the phone and after an update of the app. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action !in setOf(Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED)) return
        val store = Store(context)
        // Android 15 also reports the start of the phone when a stopped app is opened.
        if (!store.joined || !store.on || RadioService.current != null) return
        if (Build.VERSION.SDK_INT < 34) {
            RadioService.start(context)
        } else {
            // From Android 14 the microphone needs a tap after every start of the phone.
            RadioService.remind(context)
        }
    }
}
