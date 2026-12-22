package io.github.fneesa.radlink

import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import mockwebserver3.MockResponse
import mockwebserver3.MockWebServer
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Before
import org.junit.Test

class ControlTest {
    private val server = MockWebServer()
    private val events = LinkedBlockingQueue<String>()
    private lateinit var control: Control
    private val onRunner = ThreadLocal.withInitial { false }

    @Before
    fun start() {
        server.start()
        val url = server.url("/").toString().trimEnd('/')
        control = Control(url, "secret", post = { onRunner.set(true); it(); onRunner.set(false) }, wait = { 50 }, listener = object : Control.Listener {
            override fun connected() { events += if (onRunner.get()) "connected" else "wrong thread" }
            override fun lost() { events += if (onRunner.get()) "lost" else "wrong thread" }
            override fun received(text: String) { events += text }
            override fun refused(why: Control.Refusal) { events += why.name }
        })
    }

    @After
    fun stop() {
        control.stop()
        server.close()
    }

    private fun next() = events.poll(5, TimeUnit.SECONDS)
    private fun accept(greeting: String) = MockResponse.Builder().webSocketUpgrade(object : WebSocketListener() {
        override fun onOpen(webSocket: WebSocket, response: Response) { webSocket.send(greeting) }
        override fun onMessage(webSocket: WebSocket, text: String) {
            if (text == "end") webSocket.close(1000, null) else webSocket.send("got $text")
        }
    }).build()

    @Test
    fun it_connects_with_the_token_and_the_version_and_comes_back_after_a_loss() {
        server.enqueue(accept("one"))
        server.enqueue(MockResponse(code = 502))
        server.enqueue(accept("two"))
        control.start()
        assertEquals("connected", next())
        assertEquals("one", next())
        val r = server.takeRequest()
        assertEquals("/v1/connect?v=1", r.target)
        assertEquals("Bearer secret", r.headers["Authorization"])
        control.send("x")
        assertEquals("got x", next())
        control.send("end")
        assertEquals("lost", next())
        assertEquals("connected", next())
        assertEquals("two", next())
    }

    @Test
    fun a_refused_token_or_version_is_reported_and_not_tried_again() {
        server.enqueue(MockResponse(code = 401))
        control.start()
        assertEquals("REMOVED", next())
        assertNull(events.poll(300, TimeUnit.MILLISECONDS))
        assertEquals(1, server.requestCount)
        server.enqueue(MockResponse(code = 426))
        control.start()
        assertEquals("OUTDATED", next())
        assertNull(events.poll(300, TimeUnit.MILLISECONDS))
        assertEquals(2, server.requestCount)
    }

    @Test
    fun nothing_is_reported_after_stopping() {
        server.enqueue(accept("one"))
        control.start()
        next()
        next()
        control.stop()
        assertNull(events.poll(300, TimeUnit.MILLISECONDS))
    }

    @Test
    fun a_code_is_exchanged_for_a_token() {
        server.enqueue(MockResponse(body = """{"token":"abc","device":"Post 3","server":"Main"}"""))
        server.enqueue(MockResponse(code = 403, body = """{"error":"this code is wrong or no longer valid"}"""))
        server.enqueue(MockResponse(code = 502, body = "<html>"))
        val url = server.url("/").toString().trimEnd('/')
        assertEquals(Joined("abc", "Post 3", "Main"), join(JoinLink(url, "WU8E4BDK")).getOrThrow())
        val r = server.takeRequest()
        assertEquals("/v1/join", r.target)
        assertEquals("""{"code":"WU8E4BDK"}""", r.body?.utf8())
        assertEquals("this code is wrong or no longer valid", join(JoinLink(url, "A")).exceptionOrNull()?.message)
        assertEquals("the server answered 502", join(JoinLink(url, "A")).exceptionOrNull()?.message)
    }
}
