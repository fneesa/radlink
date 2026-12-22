package io.github.fneesa.radlink

import java.util.concurrent.TimeUnit
import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONException
import org.json.JSONObject

const val RELEASES = "https://github.com/fneesa/radlink/releases/latest"
private const val API = "https://api.github.com/repos/fneesa/radlink/releases/latest"

private fun parts(version: String): List<Int>? =
    version.split('.').map { it.toIntOrNull() ?: return null }.takeIf { it.size == 3 }

/** The version of a release if it is newer than [current] and contains an app. */
fun newer(current: String, release: String): String? {
    val r = try {
        JSONObject(release)
    } catch (_: JSONException) {
        return null
    }
    val files = r.optJSONArray("assets") ?: return null
    if ((0 until files.length()).none { files.optJSONObject(it)?.optString("name").orEmpty().endsWith(".apk") }) return null
    val found = r.optString("tag_name").removePrefix("v")
    val (a, b) = (parts(found) ?: return null) to (parts(current) ?: return null)
    val order = a.zip(b).map { (x, y) -> x.compareTo(y) }.firstOrNull { it != 0 } ?: 0
    return found.takeIf { order > 0 }
}

/** Blocks. Null also if the question could not be asked. */
fun findUpdate(current: String): String? = runCatching {
    val client = OkHttpClient.Builder().callTimeout(15, TimeUnit.SECONDS).build()
    client.newCall(Request.Builder().url(API).build()).execute().use { if (it.isSuccessful) newer(current, it.body.string()) else null }
}.getOrNull()
