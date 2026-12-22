package io.github.fneesa.radlink

import java.io.IOException
import java.util.concurrent.TimeUnit
import kotlin.math.min
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONException
import org.json.JSONObject

/** The version of the messages; the server refuses one it does not know. */
private const val PROTOCOL = 1

private val http = OkHttpClient.Builder()
    .connectTimeout(10, TimeUnit.SECONDS)
    .pingInterval(5, TimeUnit.SECONDS)
    .build()

data class Joined(val token: String, val device: String, val server: String)

/** Exchanges the code for a token. Blocks. The message of a failure is meant for the user. */
fun join(link: JoinLink): Result<Joined> = runCatching {
    val body = JSONObject().put("code", link.code).toString().toRequestBody("application/json".toMediaType())
    val request = Request.Builder().url(link.server + "/v1/join").post(body).build()
    http.newCall(request).execute().use { r ->
        val text = r.body.string()
        val answer = try {
            JSONObject(text)
        } catch (_: JSONException) {
            JSONObject()
        }
        if (!r.isSuccessful) throw IOException(answer.optString("error").ifEmpty { "the server answered ${r.code}" })
        if (!answer.has("token")) throw IOException("this is not a RADLINK voice server")
        Joined(answer.getString("token"), answer.optString("device"), answer.optString("server"))
    }
}

/**
 * The control connection. It comes back by itself until [stop].
 *
 * @param post brings a call to the thread of the listener, where all methods must be called too.
 * @param wait milliseconds before the given attempt, counted from 1.
 */
class Control(
    private val server: String,
    private val token: String,
    private val post: (() -> Unit) -> Unit,
    private val wait: (Int) -> Long = { min(15_000L, 1000L shl min(it - 1, 4)) },
    private val listener: Listener,
) {
    enum class Refusal { REMOVED, OUTDATED }

    interface Listener {
        fun connected()
        fun lost()
        fun received(text: String)

        /** Trying again would not help. */
        fun refused(why: Refusal)
    }

    private val lock = Any()
    private var socket: WebSocket? = null
    private var open = false
    private var attempt = 0
    private var timer: Thread? = null

    fun start() = synchronized(lock) {
        end()
        attempt = 0
        connect()
    }

    fun stop() = synchronized(lock) { end() }

    fun send(text: String) {
        synchronized(lock) { socket }?.send(text)
    }

    /** The network has changed: what was open is most likely dead, and waiting is pointless. */
    fun again() {
        val was = synchronized(lock) {
            if (socket == null && timer == null) return
            val was = open
            start()
            was
        }
        if (was) listener.lost()
    }

    private fun end() {
        timer?.interrupt()
        timer = null
        // Not close(): that waits for an answer.
        socket?.cancel()
        socket = null
        open = false
    }

    private fun connect() {
        val request = Request.Builder().url("$server/v1/connect?v=$PROTOCOL").header("Authorization", "Bearer $token")
        socket = http.newWebSocket(request.build(), Events())
    }

    private fun later() {
        attempt += 1
        val ms = wait(attempt)
        timer = Thread {
            try {
                Thread.sleep(ms)
            } catch (_: InterruptedException) {
                return@Thread
            }
            synchronized(lock) {
                if (timer === Thread.currentThread()) {
                    timer = null
                    connect()
                }
            }
        }.apply { isDaemon = true; start() }
    }

    private inner class Events : WebSocketListener() {
        /** Runs [f] unless this connection has been replaced or stopped. */
        private fun mine(s: WebSocket, f: () -> Unit) = post {
            if (synchronized(lock) { socket === s }) f()
        }

        override fun onOpen(webSocket: WebSocket, response: Response) = mine(webSocket) {
            synchronized(lock) {
                open = true
                attempt = 0
            }
            listener.connected()
        }

        override fun onMessage(webSocket: WebSocket, text: String) = mine(webSocket) { listener.received(text) }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(1000, null)
            over(webSocket, null)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = over(webSocket, response?.code)

        private fun over(s: WebSocket, code: Int?) = mine(s) {
            val why = when (code) {
                401 -> Refusal.REMOVED
                426 -> Refusal.OUTDATED
                else -> null
            }
            val was = synchronized(lock) {
                val was = open
                end()
                if (why == null) later()
                was
            }
            if (was) listener.lost()
            if (why != null) listener.refused(why)
        }
    }
}
