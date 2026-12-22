package io.github.fneesa.radlink

enum class Tone {
    /** Speak now. */
    PERMIT,

    /** Someone else speaks, or this device may not. */
    BUSY,

    /** Nobody hears you. */
    WARN,

    /** Your time is over. */
    ENDED,
}

sealed interface State {
    data object Offline : State
    data object Connecting : State
    data object Idle : State
    data object Asking : State
    data object Speaking : State
    data class Listening(val name: String) : State
    data object InCall : State
}

/** What the phone has to do. */
sealed interface Act {
    /** Answered with [Talk.microphone]. */
    data object OpenMicrophone : Act
    data object CloseMicrophone : Act
    data class Play(val tone: Tone) : Act

    /** Answered with [Talk.room]. */
    data class JoinRoom(val group: String, val url: String, val token: String, val speak: Boolean) : Act
    data object LeaveRoom : Act

    /** Play the voice of this device and of no other. */
    data class Hear(val device: String?) : Act

    /** The administrator has removed this device. */
    data object Removed : Act
}

/**
 * Decides when the microphone is open and who is heard. No Android and no clock: all calls come
 * from one thread, and [everySecond] is the time.
 *
 * @param firstPress differs from run to run, because the server refuses the press it has cut off.
 */
class Talk(firstPress: Long, private val send: (String) -> Unit, private val act: (Act) -> Unit) {
    private companion object {
        /** The server frees the floor after the same time. */
        const val PATIENCE = 3
        const val RETRY = 3
    }

    private enum class Floor { NONE, ASKING, OPENING, SPEAKING }

    var groups: List<Group> = emptyList()
        private set
    var group: String? = null
        private set
    var online = 0
        private set

    /** Why the last press was refused, in the words of the protocol. */
    var refusal: String? = null
        private set

    private var me = ""
    private var connected = false
    private var selected = false
    private var inRoom = false
    private var inCall = false
    private var pressed = false
    private var warning = false
    private var next = firstPress
    private var press = 0L
    private var floor = Floor.NONE
    private var holder: Speaker? = null
    private var heard: String? = null
    private var quiet = 0
    private var waiting = 0

    val state: State
        get() {
            val other = holder
            return when {
                !connected -> State.Offline
                inCall -> State.InCall
                !inRoom || !selected -> State.Connecting
                floor == Floor.SPEAKING -> State.Speaking
                floor != Floor.NONE -> State.Asking
                other != null -> State.Listening(other.name)
                else -> State.Idle
            }
        }

    fun connected() {
        connected = true
        selected = false
    }

    fun lost() {
        connected = false
        selected = false
        holder = null
        stop(Tone.WARN, tell = false)
        // The person may still be talking, so the tone goes on until they let go.
        warning = pressed
        hear()
    }

    /** The voice connection works, or no longer does. */
    fun room(joined: Boolean) {
        // A connection that worked is made again at once, one that cannot be made only now and then.
        waiting = if (inRoom && !joined) RETRY - 1 else 0
        inRoom = joined
        if (!joined) {
            stop(Tone.WARN)
            warning = pressed
        }
        hear()
    }

    fun choose(id: String) {
        if (id == group) return
        stop(null)
        group = id
        if (connected && groups.isNotEmpty()) enter()
    }

    private fun enter() {
        val id = group ?: return
        if (inRoom || selected) act(Act.LeaveRoom)
        inRoom = false
        holder = null
        online = 0
        waiting = 0
        hear()
        selected = true
        send(Protocol.select(id))
    }

    fun incoming(m: Incoming) {
        when (m) {
            is Incoming.Welcome -> welcome(m)
            is Incoming.Access -> groups.find { it.id == group && it.id == m.group }?.let {
                act(Act.JoinRoom(m.group, m.url, m.token, it.maySpeak))
            }
            is Incoming.Granted -> when {
                floor == Floor.ASKING && m.id == press -> {
                    floor = Floor.OPENING
                    quiet = 0
                    act(Act.OpenMicrophone)
                }
                floor == Floor.NONE || m.id != press -> send(Protocol.release(m.id))
            }
            is Incoming.Renewed -> if (m.id == press) quiet = 0
            is Incoming.Denied -> if (floor == Floor.ASKING && m.id == press) {
                floor = Floor.NONE
                refusal = m.reason
                act(Act.Play(Tone.BUSY))
            }
            is Incoming.Revoked -> if (m.id == press && floor != Floor.NONE) {
                stop(if (m.reason == "lost") Tone.WARN else Tone.ENDED, tell = false)
                refusal = m.reason
            }
            is Incoming.Floor -> if (m.group == group) {
                holder = m.holder?.takeIf { it.name != me }
                hear()
            }
            is Incoming.Members -> if (m.group == group) online = m.online
            Incoming.Removed -> {
                lost()
                leave()
                act(Act.Removed)
            }
        }
    }

    private fun welcome(m: Incoming.Welcome) {
        me = m.device
        groups = m.groups
        if (groups.none { it.id == group }) {
            stop(Tone.ENDED)
            if (group != null) leave()
            group = groups.firstOrNull()?.id
            selected = false
        }
        if (!selected) enterAgain()
    }

    /** Selects without leaving the room: after a short loss the voice connection may still be fine. */
    private fun enterAgain() {
        val id = group ?: return
        waiting = 0
        selected = true
        send(Protocol.select(id))
    }

    private fun leave() {
        inRoom = false
        holder = null
        online = 0
        act(Act.LeaveRoom)
        hear()
    }

    fun press() {
        if (pressed) return
        pressed = true
        refusal = null
        if (!connected || !selected || !inRoom || inCall) {
            warning = true
            act(Act.Play(Tone.WARN))
            return
        }
        press = next++
        floor = Floor.ASKING
        quiet = 0
        send(Protocol.request(press))
    }

    fun letGo() {
        pressed = false
        warning = false
        stop(null)
    }

    /** The answer to [Act.OpenMicrophone]. */
    fun microphone(open: Boolean) {
        if (floor != Floor.OPENING) {
            if (open && floor != Floor.SPEAKING) act(Act.CloseMicrophone)
        } else if (open) {
            floor = Floor.SPEAKING
            act(Act.Play(Tone.PERMIT))
        } else {
            stop(Tone.WARN)
        }
    }

    fun phoneCall(active: Boolean) {
        inCall = active
        if (active) stop(null)
        hear()
    }

    fun everySecond() {
        if (warning) act(Act.Play(Tone.WARN))
        if (floor != Floor.NONE) {
            quiet += 1
            // Also while asking: an answer that comes later opens nothing.
            if (quiet >= PATIENCE) {
                stop(Tone.WARN)
                warning = pressed
            } else if (floor != Floor.ASKING) {
                send(Protocol.renew(press))
            }
        }
        if (connected && selected && !inRoom) {
            waiting += 1
            if (waiting >= RETRY) enterAgain()
        }
    }

    /** Ends speaking or asking, whatever the reason. The microphone comes first. */
    private fun stop(tone: Tone?, tell: Boolean = true) {
        val was = floor
        floor = Floor.NONE
        if (was == Floor.NONE) return
        if (was != Floor.ASKING) act(Act.CloseMicrophone)
        if (tone != null) act(Act.Play(tone))
        if (tell) send(Protocol.release(press))
    }

    private fun hear() {
        val now = holder?.device?.takeIf { connected && inRoom && !inCall }
        if (now == heard) return
        heard = now
        act(Act.Hear(now))
    }
}
