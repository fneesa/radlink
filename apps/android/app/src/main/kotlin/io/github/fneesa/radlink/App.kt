package io.github.fneesa.radlink

import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import android.os.Build

class App : Application() {
    companion object {
        const val CONNECTION = "connection"
        const val ATTENTION = "attention"
    }

    override fun onCreate() {
        super.onCreate()
        if (Build.VERSION.SDK_INT < 26) return
        getSystemService(NotificationManager::class.java).createNotificationChannels(
            listOf(
                NotificationChannel(CONNECTION, getString(R.string.channel), NotificationManager.IMPORTANCE_LOW),
                NotificationChannel(ATTENTION, getString(R.string.channel_attention), NotificationManager.IMPORTANCE_HIGH),
            ),
        )
    }
}
