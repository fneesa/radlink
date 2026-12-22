package io.github.fneesa.radlink

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ProtocolTest {
    @Test
    fun messages_of_the_server_are_read() {
        val cases = mapOf(
            """{"type":"welcome","device":"Post 3","groups":[{"id":"g-1","name":"Ops","may_speak":true}]}""" to
                Incoming.Welcome("Post 3", listOf(Group("g-1", "Ops", true))),
            """{"type":"access","group":"g-1","url":"wss://x","token":"t"}""" to Incoming.Access("g-1", "wss://x", "t"),
            """{"type":"granted","id":7,"limit_secs":60}""" to Incoming.Granted(7, 60),
            """{"type":"renewed","id":7}""" to Incoming.Renewed(7),
            """{"type":"denied","id":7,"reason":"busy"}""" to Incoming.Denied(7, "busy"),
            """{"type":"revoked","id":7,"reason":"time_limit"}""" to Incoming.Revoked(7, "time_limit"),
            """{"type":"floor","group":"g-1","holder":{"device":"d-1","name":"Dewi"}}""" to
                Incoming.Floor("g-1", Speaker("d-1", "Dewi")),
            """{"type":"floor","group":"g-1","holder":null}""" to Incoming.Floor("g-1", null),
            """{"type":"members","group":"g-1","online":4}""" to Incoming.Members("g-1", 4),
            """{"type":"removed"}""" to Incoming.Removed,
        )
        for ((text, expected) in cases) assertEquals(expected, Protocol.parse(text))
    }

    @Test
    fun an_unknown_or_damaged_message_changes_nothing() {
        for (text in listOf("""{"type":"new thing","id":1}""", """{"type":"granted"}""", "[]", "x", "")) {
            assertNull(text, Protocol.parse(text))
        }
    }

    @Test
    fun a_new_field_does_no_harm() {
        assertEquals(Incoming.Renewed(7), Protocol.parse("""{"type":"renewed","id":7,"at":"1999-01-01T00:00:00Z"}"""))
    }

    @Test
    fun messages_to_the_server_are_what_it_expects() {
        // The same texts are in the tests of the server.
        assertEquals("""{"type":"floor_request","id":7}""", Protocol.request(7))
        assertEquals("""{"type":"floor_renew","id":7}""", Protocol.renew(7))
        assertEquals("""{"type":"floor_release","id":7}""", Protocol.release(7))
        assertEquals("""{"type":"select","group":"g-1"}""", Protocol.select("g-1"))
    }

    @Test
    fun a_join_link_is_read_and_needs_a_secure_server() {
        val link = "radlink://join?server=https%3A%2F%2Fvoice.example.org&code=WU8E4BDK"
        assertEquals(JoinLink("https://voice.example.org", "WU8E4BDK"), JoinLink.parse(link, allowHttp = false))
        assertEquals(JoinLink("https://voice.example.org", "WU8E4BDK"), JoinLink.of("voice.example.org/", " wu8e-4bdk ", false))
        val plain = "radlink://join?server=http%3A%2F%2F10.0.2.2%3A8300&code=WU8E4BDK"
        assertNull(JoinLink.parse(plain, allowHttp = false))
        assertEquals("http://10.0.2.2:8300", JoinLink.parse(plain, allowHttp = true)?.server)
        for (bad in listOf("https://example.org", "radlink://join?server=https%3A%2F%2Fa.b", "radlink://x?server=https%3A%2F%2Fa.b&code=A", "")) {
            assertNull(bad, JoinLink.parse(bad, allowHttp = true))
        }
    }
}
