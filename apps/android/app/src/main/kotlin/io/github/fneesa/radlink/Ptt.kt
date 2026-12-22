package io.github.fneesa.radlink

/** The button that talks, besides the one on the screen. */
sealed interface PttChoice {
    data object Screen : PttChoice
    data class Key(val code: Int) : PttChoice
    data class Broadcast(val down: String, val up: String) : PttChoice

    /** The button of a headset sends one short press, so: press to talk, press again to stop. */
    data object Headset : PttChoice

    fun text(): String = when (this) {
        Screen -> "screen"
        Headset -> "headset"
        is Key -> "key $code"
        is Broadcast -> "broadcast $down $up"
    }

    companion object {
        /** Anything unreadable means: only the button on the screen. */
        fun parse(text: String?): PttChoice {
            val words = text.orEmpty().split(' ')
            return when {
                words[0] == "headset" -> Headset
                words[0] == "key" && words.size == 2 -> words[1].toIntOrNull()?.let { Key(it) } ?: Screen
                words[0] == "broadcast" && words.size == 3 -> Broadcast(words[1], words[2])
                else -> Screen
            }
        }
    }
}

/** Turns all kinds of buttons into press and let go. */
class Ptt(private val press: () -> Unit, private val letGo: () -> Unit) {
    companion object {
        const val SCREEN = "screen"
        private const val KEY = "key"
        private const val BROADCAST = "broadcast"
        private const val TOGGLE = "toggle"

        /**
         * Names some makers use. Found in public sources and not tested with these devices;
         * others can be typed in.
         */
        val KNOWN = listOf(
            PttChoice.Broadcast("android.intent.action.PTT.down", "android.intent.action.PTT.up"),
            PttChoice.Broadcast("com.sonim.intent.action.PTT_KEY_DOWN", "com.sonim.intent.action.PTT_KEY_UP"),
            PttChoice.Broadcast("com.symbol.wfc.ptt_pressed", "com.symbol.wfc.ptt_released"),
        )

        /** Back, home, and what moves around the screen: these must keep their meaning. */
        private val RESERVED = setOf(3, 4, 19, 20, 21, 22, 23, 61, 66, 82, 160, 187)
    }

    var choice: PttChoice = PttChoice.Screen
        set(value) {
            releaseAll()
            field = value
        }

    /** While set, a press is reported here and nobody talks. */
    var learn: ((PttChoice) -> Unit)? = null
        set(value) {
            releaseAll()
            field = value
        }

    private val held = mutableSetOf<String>()

    fun set(source: String, down: Boolean) {
        if (learn != null) return
        val before = held.isNotEmpty()
        if (down) held += source else held -= source
        val now = held.isNotEmpty()
        if (now && !before) press()
        if (!now && before) letGo()
    }

    /** True if the key is used here and must have no other effect. */
    fun key(code: Int, down: Boolean): Boolean {
        val learn = learn
        if (learn != null) {
            if (code in RESERVED) return false
            if (down) learn(PttChoice.Key(code))
            return true
        }
        if (choice != PttChoice.Key(code)) return false
        set(KEY, down)
        return true
    }

    fun broadcast(action: String) {
        val learn = learn
        if (learn != null) {
            KNOWN.plus(choice).filterIsInstance<PttChoice.Broadcast>().find { it.down == action }?.let(learn)
            return
        }
        val c = choice as? PttChoice.Broadcast ?: return
        if (action == c.down) set(BROADCAST, true)
        if (action == c.up) set(BROADCAST, false)
    }

    fun headset() {
        val learn = learn
        if (learn != null) learn(PttChoice.Headset) else if (choice == PttChoice.Headset) toggle()
    }

    /** For buttons that cannot be held. */
    fun toggle() = set(TOGGLE, TOGGLE !in held)

    /** The next press of a toggle must start to talk, not end what is over already. */
    fun floorEnded() {
        if (TOGGLE in held) set(TOGGLE, false)
    }

    fun releaseAll() {
        if (held.isEmpty()) return
        held.clear()
        letGo()
    }
}
