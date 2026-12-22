package io.github.fneesa.radlink

import android.accessibilityservice.AccessibilityService
import android.view.KeyEvent
import android.view.accessibility.AccessibilityEvent

/** Off unless the user turns it on in the settings of the phone. Sees keys, never the screen. */
class KeyService : AccessibilityService() {
    override fun onKeyEvent(event: KeyEvent): Boolean =
        RadioService.current?.ptt?.key(event.keyCode, event.action == KeyEvent.ACTION_DOWN) ?: false

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}

    override fun onInterrupt() {}
}
