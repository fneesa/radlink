package io.github.fneesa.radlink

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PttTest {
    private val log = mutableListOf<String>()
    private val ptt = Ptt(press = { log += "press" }, letGo = { log += "let go" })

    @Test
    fun only_the_chosen_key_talks() {
        ptt.choice = PttChoice.Key(285)
        assertFalse(ptt.key(24, true))
        assertTrue(ptt.key(285, true))
        assertTrue("a key that is held is repeated", ptt.key(285, true))
        assertTrue(ptt.key(285, false))
        assertEquals(listOf("press", "let go"), log)
    }

    @Test
    fun two_buttons_held_together_are_one_press() {
        ptt.choice = PttChoice.Key(285)
        ptt.set(Ptt.SCREEN, true)
        ptt.key(285, true)
        ptt.set(Ptt.SCREEN, false)
        assertEquals(listOf("press"), log)
        ptt.key(285, false)
        assertEquals(listOf("press", "let go"), log)
    }

    @Test
    fun a_broadcast_pair_presses_and_lets_go() {
        ptt.choice = PttChoice.Broadcast("x.DOWN", "x.UP")
        ptt.broadcast("other.DOWN")
        ptt.broadcast("x.DOWN")
        ptt.broadcast("x.UP")
        assertEquals(listOf("press", "let go"), log)
    }

    @Test
    fun a_toggle_talks_until_the_next_press_or_until_the_floor_ends() {
        ptt.toggle()
        ptt.toggle()
        ptt.toggle()
        ptt.floorEnded()
        ptt.toggle()
        assertEquals(listOf("press", "let go", "press", "let go", "press"), log)
    }

    @Test
    fun the_end_of_the_floor_does_not_let_go_of_a_held_button() {
        ptt.set(Ptt.SCREEN, true)
        ptt.floorEnded()
        assertEquals("it needs a new press", listOf("press"), log)
    }

    @Test
    fun while_a_button_is_learned_nobody_talks() {
        val found = mutableListOf<PttChoice>()
        ptt.choice = PttChoice.Key(285)
        ptt.set(Ptt.SCREEN, true)
        ptt.learn = { found += it }
        assertEquals("what was held is let go", listOf("press", "let go"), log)
        assertTrue(ptt.key(285, true))
        ptt.key(285, false)
        ptt.broadcast("com.sonim.intent.action.PTT_KEY_DOWN")
        ptt.broadcast("com.sonim.intent.action.PTT_KEY_UP")
        ptt.headset()
        assertEquals(
            listOf(
                PttChoice.Key(285),
                PttChoice.Broadcast("com.sonim.intent.action.PTT_KEY_DOWN", "com.sonim.intent.action.PTT_KEY_UP"),
                PttChoice.Headset,
            ),
            found,
        )
        assertEquals(2, log.size)
        assertFalse("keys that move around the screen stay usable", ptt.key(20, true))
    }

    @Test
    fun a_choice_survives_being_stored() {
        for (c in listOf(PttChoice.Screen, PttChoice.Headset, PttChoice.Key(285), PttChoice.Broadcast("a.b", "a.c"))) {
            assertEquals(c, PttChoice.parse(c.text()))
        }
        for (bad in listOf(null, "", "key x", "broadcast a", "?")) assertEquals(PttChoice.Screen, PttChoice.parse(bad))
    }
}
