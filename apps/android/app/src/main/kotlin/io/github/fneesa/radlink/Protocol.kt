package io.github.fneesa.radlink

import java.net.URI
import java.net.URLDecoder
import org.json.JSONException
import org.json.JSONObject

data class Group(val id: String, val name: String, val maySpeak: Boolean)

data class Speaker(val device: String, val name: String)

/** What the server says. */
sealed interface Incoming {
    data class Welcome(val device: String, val groups: List<Group>) : Incoming
    data class Access(val group: String, val url: String, val token: String) : Incoming
    data class Granted(val id: Long, val limitSecs: Int) : Incoming
    data class Renewed(val id: Long) : Incoming
    data class Denied(val id: Long, val reason: String) : Incoming
    data class Revoked(val id: Long, val reason: String) : Incoming
    data class Floor(val group: String, val holder: Speaker?) : Incoming
    data class Members(val group: String, val online: Int) : Incoming
    data object Removed : Incoming
}

object Protocol {
    /** Null for anything this version does not know. */
    fun parse(text: String): Incoming? = try {
        read(JSONObject(text))
    } catch (_: JSONException) {
        null
    }

    private fun read(m: JSONObject): Incoming? = when (m.getString("type")) {
        "welcome" -> {
            val list = m.getJSONArray("groups")
            Incoming.Welcome(
                m.getString("device"),
                (0 until list.length()).map { list.getJSONObject(it) }
                    .map { Group(it.getString("id"), it.getString("name"), it.getBoolean("may_speak")) },
            )
        }
        "access" -> Incoming.Access(m.getString("group"), m.getString("url"), m.getString("token"))
        "granted" -> Incoming.Granted(m.getLong("id"), m.getInt("limit_secs"))
        "renewed" -> Incoming.Renewed(m.getLong("id"))
        "denied" -> Incoming.Denied(m.getLong("id"), m.getString("reason"))
        "revoked" -> Incoming.Revoked(m.getLong("id"), m.getString("reason"))
        "floor" -> Incoming.Floor(
            m.getString("group"),
            m.optJSONObject("holder")?.let { Speaker(it.getString("device"), it.getString("name")) },
        )
        "members" -> Incoming.Members(m.getString("group"), m.getInt("online"))
        "removed" -> Incoming.Removed
        else -> null
    }

    fun select(group: String) = """{"type":"select","group":${JSONObject.quote(group)}}"""
    fun request(id: Long) = """{"type":"floor_request","id":$id}"""
    fun renew(id: Long) = """{"type":"floor_renew","id":$id}"""
    fun release(id: Long) = """{"type":"floor_release","id":$id}"""
}

/** What an administrator gives to a new device, as a QR code or typed in. */
data class JoinLink(val server: String, val code: String) {
    companion object {
        fun parse(link: String, allowHttp: Boolean): JoinLink? {
            if (!link.startsWith("radlink://join?")) return null
            val fields = link.substringAfter('?').split('&').associate {
                it.substringBefore('=') to try {
                    URLDecoder.decode(it.substringAfter('=', ""), "UTF-8")
                } catch (_: IllegalArgumentException) {
                    ""
                }
            }
            return of(fields["server"].orEmpty(), fields["code"].orEmpty(), allowHttp)
        }

        /** Null if the server or the code cannot be right. */
        fun of(server: String, code: String, allowHttp: Boolean): JoinLink? {
            val typed = server.trim().trimEnd('/')
            val url = if ("://" in typed) typed else "https://$typed"
            val uri = runCatching { URI(url) }.getOrNull() ?: return null
            val secure = uri.scheme == "https" || (allowHttp && uri.scheme == "http")
            val clean = code.filter { it.isLetterOrDigit() }.uppercase()
            if (!secure || uri.host.isNullOrEmpty() || clean.isEmpty()) return null
            return JoinLink(url, clean)
        }
    }
}
