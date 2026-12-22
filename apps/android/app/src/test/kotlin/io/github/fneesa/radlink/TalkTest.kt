package io.github.fneesa.radlink

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TalkTest {
    private val sent = mutableListOf<String>()
    private val acts = mutableListOf<Act>()
    private val talk = Talk(firstPress = 100, send = { sent += it }, act = { acts += it })

    private val ops = Group("g-1", "Operations", maySpeak = true)
    private val guard = Group("g-2", "Guard", maySpeak = false)

    /** Connected, in the group Operations, and in its room. */
    private fun ready() {
        talk.connected()
        talk.incoming(Incoming.Welcome("Post 3", listOf(ops, guard)))
        talk.incoming(Incoming.Access("g-1", "wss://x", "t"))
        talk.room(true)
        assertEquals(State.Idle, talk.state)
        clear()
    }

    private fun clear() {
        sent.clear()
        acts.clear()
    }

    private fun speaking() {
        ready()
        talk.press()
        talk.incoming(Incoming.Granted(100, 60))
        talk.microphone(true)
        assertEquals(State.Speaking, talk.state)
        clear()
    }

    private fun holder(id: String, name: String) = Incoming.Floor("g-1", Speaker(id, name))

    @Test
    fun connecting_selects_a_group_and_joins_its_room() {
        assertEquals(State.Offline, talk.state)
        talk.connected()
        assertEquals(State.Connecting, talk.state)
        talk.incoming(Incoming.Welcome("Post 3", listOf(ops, guard)))
        assertEquals(listOf(Protocol.select("g-1")), sent)
        talk.incoming(Incoming.Access("g-1", "wss://x", "t"))
        assertEquals(listOf<Act>(Act.JoinRoom("g-1", "wss://x", "t", speak = true)), acts)
        assertEquals("not ready before the voice is", State.Connecting, talk.state)
        talk.room(true)
        assertEquals(State.Idle, talk.state)
    }

    @Test
    fun the_group_chosen_before_is_selected_again_if_it_still_exists() {
        talk.choose("g-2")
        talk.connected()
        talk.incoming(Incoming.Welcome("Post 3", listOf(ops, guard)))
        assertEquals(listOf(Protocol.select("g-2")), sent)
        clear()
        talk.incoming(Incoming.Welcome("Post 3", listOf(ops)))
        assertEquals(listOf(Protocol.select("g-1")), sent)
        assertTrue(Act.LeaveRoom in acts)
    }

    @Test
    fun the_microphone_opens_only_after_the_grant() {
        ready()
        talk.press()
        assertEquals(State.Asking, talk.state)
        assertEquals(listOf(Protocol.request(100)), sent)
        assertEquals(emptyList<Act>(), acts)
        talk.incoming(Incoming.Granted(100, 60))
        assertEquals(listOf<Act>(Act.OpenMicrophone), acts)
        talk.microphone(true)
        assertEquals("the tone means: speak now", listOf(Act.OpenMicrophone, Act.Play(Tone.PERMIT)), acts)
        talk.letGo()
        assertEquals(Act.CloseMicrophone, acts.last())
        assertEquals(Protocol.release(100), sent.last())
        assertEquals(State.Idle, talk.state)
    }

    @Test
    fun a_grant_after_letting_go_is_given_back_and_opens_nothing() {
        ready()
        talk.press()
        talk.letGo()
        clear()
        talk.incoming(Incoming.Granted(100, 60))
        assertEquals(listOf(Protocol.release(100)), sent)
        assertEquals(emptyList<Act>(), acts)
        assertEquals(State.Idle, talk.state)
    }

    @Test
    fun a_grant_for_an_earlier_press_does_not_open_the_microphone_for_the_next() {
        ready()
        talk.press()
        talk.letGo()
        talk.press()
        clear()
        talk.incoming(Incoming.Granted(100, 60))
        assertEquals(emptyList<Act>(), acts)
        talk.incoming(Incoming.Granted(101, 60))
        assertEquals(listOf<Act>(Act.OpenMicrophone), acts)
    }

    @Test
    fun a_microphone_that_does_not_open_gives_the_floor_back_and_warns() {
        ready()
        talk.press()
        talk.incoming(Incoming.Granted(100, 60))
        clear()
        talk.microphone(false)
        assertEquals(listOf(Protocol.release(100)), sent)
        assertTrue(Act.Play(Tone.WARN) in acts && Act.CloseMicrophone in acts)
        assertEquals(State.Idle, talk.state)
    }

    @Test
    fun losing_the_connection_closes_the_microphone_at_once_and_warns() {
        speaking()
        talk.lost()
        assertEquals(State.Offline, talk.state)
        assertEquals(listOf(Act.CloseMicrophone, Act.Play(Tone.WARN)), acts.take(2))
        assertEquals("nothing can be sent any more", emptyList<String>(), sent)
        clear()
        talk.everySecond()
        assertEquals("until the button is let go", listOf<Act>(Act.Play(Tone.WARN)), acts)
        talk.letGo()
        talk.everySecond()
        assertEquals(1, acts.size)
    }

    @Test
    fun losing_the_room_closes_the_microphone_and_gives_the_floor_back() {
        speaking()
        talk.room(false)
        assertEquals(State.Connecting, talk.state)
        assertEquals(listOf(Act.CloseMicrophone, Act.Play(Tone.WARN)), acts.take(2))
        assertEquals(listOf(Protocol.release(100)), sent)
        clear()
        talk.everySecond()
        assertEquals("asks for new access at once", listOf(Protocol.select("g-1")), sent)
        clear()
        talk.room(false)
        repeat(2) { talk.everySecond() }
        assertEquals("but not all the time while it cannot be had", emptyList<String>(), sent)
        talk.everySecond()
        assertEquals(listOf(Protocol.select("g-1")), sent)
    }

    @Test
    fun silence_of_the_server_while_speaking_counts_as_a_lost_floor() {
        speaking()
        talk.everySecond()
        talk.incoming(Incoming.Renewed(100))
        repeat(2) { talk.everySecond() }
        assertEquals(State.Speaking, talk.state)
        talk.everySecond()
        assertFalse(talk.state == State.Speaking)
        assertTrue(Act.CloseMicrophone in acts && Act.Play(Tone.WARN) in acts)
    }

    @Test
    fun pressing_without_a_connection_warns_for_as_long_as_the_button_is_held() {
        talk.press()
        assertEquals(listOf<Act>(Act.Play(Tone.WARN)), acts)
        talk.everySecond()
        assertEquals(2, acts.size)
        talk.letGo()
        talk.everySecond()
        assertEquals(2, acts.size)
        assertEquals(emptyList<String>(), sent)
    }

    @Test
    fun a_button_held_since_before_the_connection_does_not_open_the_microphone() {
        talk.press()
        talk.connected()
        talk.incoming(Incoming.Welcome("Post 3", listOf(ops)))
        talk.incoming(Incoming.Access("g-1", "wss://x", "t"))
        talk.room(true)
        talk.everySecond()
        assertFalse(sent.contains(Protocol.request(100)))
        assertFalse(Act.OpenMicrophone in acts)
    }

    @Test
    fun after_a_short_loss_the_group_is_selected_before_anyone_can_speak() {
        ready()
        talk.lost()
        talk.connected()
        assertEquals("the server does not know the group yet", State.Connecting, talk.state)
        talk.incoming(Incoming.Welcome("Post 3", listOf(ops, guard)))
        assertEquals("the voice connection was never lost", State.Idle, talk.state)
    }

    @Test
    fun a_repeated_key_event_is_one_press() {
        ready()
        repeat(5) { talk.press() }
        assertEquals(listOf(Protocol.request(100)), sent)
    }

    @Test
    fun a_refusal_is_heard_and_nothing_opens() {
        ready()
        talk.press()
        talk.incoming(Incoming.Denied(100, "busy"))
        assertEquals(listOf<Act>(Act.Play(Tone.BUSY)), acts)
        assertEquals(State.Idle, talk.state)
        assertEquals("busy", talk.refusal)
        talk.letGo()
        assertEquals("nothing to give back", listOf(Protocol.request(100)), sent)
        talk.press()
        assertEquals(null, talk.refusal)
    }

    @Test
    fun an_unanswered_request_ends_after_three_seconds() {
        ready()
        talk.press()
        repeat(3) { talk.everySecond() }
        assertEquals(State.Idle, talk.state)
        assertEquals(Protocol.release(100), sent.last())
        assertTrue(Act.Play(Tone.WARN) in acts)
    }

    @Test
    fun only_the_holder_is_heard() {
        ready()
        talk.incoming(holder("d-2", "Dewi"))
        assertEquals(listOf<Act>(Act.Hear("d-2")), acts)
        assertEquals(State.Listening("Dewi"), talk.state)
        talk.incoming(Incoming.Floor("g-2", Speaker("d-9", "x")))
        assertEquals("another group", State.Listening("Dewi"), talk.state)
        talk.incoming(Incoming.Floor("g-1", null))
        assertEquals(listOf(Act.Hear("d-2"), Act.Hear(null)), acts)
        assertEquals(State.Idle, talk.state)
    }

    @Test
    fun one_does_not_hear_oneself() {
        speaking()
        talk.incoming(holder("d-1", "Post 3"))
        assertEquals(State.Speaking, talk.state)
        assertFalse(acts.any { it is Act.Hear && it.device != null })
        talk.letGo()
        assertEquals("the server still names this device for a moment", State.Idle, talk.state)
    }

    @Test
    fun a_revoked_floor_needs_a_new_press() {
        speaking()
        talk.incoming(Incoming.Revoked(100, "time_limit"))
        assertEquals(listOf(Act.CloseMicrophone, Act.Play(Tone.ENDED)), acts)
        assertEquals(State.Idle, talk.state)
        clear()
        talk.press()
        talk.everySecond()
        assertEquals("the button is still held", emptyList<String>(), sent)
        talk.letGo()
        talk.press()
        assertEquals(listOf(Protocol.request(101)), sent)
    }

    @Test
    fun renewal_is_sent_every_second_while_speaking() {
        speaking()
        talk.everySecond()
        talk.incoming(Incoming.Renewed(100))
        talk.everySecond()
        assertEquals(listOf(Protocol.renew(100), Protocol.renew(100)), sent)
        talk.letGo()
        clear()
        talk.everySecond()
        assertEquals(emptyList<String>(), sent)
    }

    @Test
    fun changing_the_group_ends_the_transmission_and_changes_the_room() {
        speaking()
        talk.choose("g-2")
        assertEquals(listOf(Protocol.release(100), Protocol.select("g-2")), sent)
        assertEquals(Act.CloseMicrophone, acts.first())
        assertTrue(Act.LeaveRoom in acts)
        assertEquals(State.Connecting, talk.state)
        talk.incoming(Incoming.Access("g-1", "wss://x", "old"))
        assertFalse("access for the group before", acts.any { it is Act.JoinRoom })
    }

    @Test
    fun a_phone_call_ends_the_transmission_and_the_voices() {
        speaking()
        talk.phoneCall(true)
        assertEquals(State.InCall, talk.state)
        assertEquals(listOf(Protocol.release(100)), sent)
        assertTrue(Act.CloseMicrophone in acts)
        clear()
        talk.incoming(holder("d-2", "Dewi"))
        talk.press()
        assertFalse(acts.any { it is Act.Hear && it.device != null })
        assertEquals(emptyList<String>(), sent)
        clear()
        talk.phoneCall(false)
        assertEquals(listOf<Act>(Act.Hear("d-2")), acts)
        assertEquals(State.Listening("Dewi"), talk.state)
    }

    @Test
    fun a_removed_device_stops_everything() {
        speaking()
        talk.incoming(Incoming.Removed)
        assertEquals(State.Offline, talk.state)
        assertTrue(listOf(Act.CloseMicrophone, Act.LeaveRoom, Act.Removed).all { it in acts })
    }

    @Test
    fun without_a_group_a_press_is_refused_here() {
        talk.connected()
        talk.incoming(Incoming.Welcome("Post 3", emptyList()))
        talk.press()
        assertEquals(listOf<Act>(Act.Play(Tone.WARN)), acts)
        assertEquals(emptyList<String>(), sent)
    }
}
