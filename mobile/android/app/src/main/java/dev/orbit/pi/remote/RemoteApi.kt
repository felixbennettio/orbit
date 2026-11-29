package dev.orbit.pi.remote

import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import org.json.JSONObject
import java.net.URI
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import javax.net.ssl.HttpsURLConnection

internal data class ConnectionSettings(val endpoint: String, val token: String)

internal class RemoteApi(private val settings: ConnectionSettings) {
    private val endpoint = URI(settings.endpoint.trim().trimEnd('/'))

    init {
        require(endpoint.scheme.equals("https", true) && !endpoint.host.isNullOrBlank() &&
            endpoint.userInfo == null && endpoint.rawQuery == null && endpoint.rawFragment == null) {
            "Enter a valid HTTPS server address."
        }
        require(settings.token.isNotEmpty() && settings.token.none(Char::isWhitespace)) {
            "Enter an access token without spaces."
        }
    }

    fun sessions(): JSONObject = request("sessions")

    fun events(id: String, cursor: Long, onConnect: (HttpsURLConnection) -> Unit): JSONObject =
        request("sessions/${validatedId(id)}/events?after=$cursor", onConnect = onConnect)

    fun send(id: String, action: String, text: String? = null, approvalId: String? = null) {
        val body = JSONObject().put("action", action)
        text?.let { body.put("text", it) }
        approvalId?.let { body.put("approvalId", it) }
        request("sessions/${validatedId(id)}/commands", body)
    }

    private fun validatedId(id: String): String {
        require(id.matches(Regex("[a-f0-9]{32}"))) { "The service sent an invalid session identifier." }
        return id
    }

    private fun request(
        path: String,
        body: JSONObject? = null,
        onConnect: (HttpsURLConnection) -> Unit = {}
    ): JSONObject {
        val connection = URI("$endpoint/v1/$path").toURL().openConnection() as HttpsURLConnection
        try {
            connection.instanceFollowRedirects = false
            connection.connectTimeout = 8_000
            connection.readTimeout = 26_000
            connection.useCaches = false
            connection.setRequestProperty("Authorization", "Bearer ${settings.token}")
            onConnect(connection)
            if (body != null) {
                connection.requestMethod = "POST"
                connection.doOutput = true
                connection.setRequestProperty("Content-Type", "application/json")
                connection.outputStream.use { it.write(body.toString().toByteArray(Charsets.UTF_8)) }
            }
            val status = connection.responseCode
            if (status !in 200..299) throw ServerError(status)
            if (status == 204) return JSONObject()
            return connection.inputStream.bufferedReader(Charsets.UTF_8).use { JSONObject(it.readText()) }
        } finally {
            connection.disconnect()
        }
    }
}

internal class ServerError(val status: Int) : Exception(
    when (status) {
        401 -> "The server rejected the access token."
        404 -> "This session is no longer available."
        409 -> "The session or approval changed. Refresh the session."
        504 -> "Pi has not confirmed the action. Check the conversation before retrying."
        else -> "The service reported HTTP $status."
    }
)

internal class CredentialStore(private val preferences: SharedPreferences) {
    private val alias = "orbit-remote-v1"

    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey(alias, null) as? SecretKey)?.let { return it }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        generator.init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .build())
        return generator.generateKey()
    }

    fun read(): ConnectionSettings? {
        val address = preferences.getString("endpoint", null) ?: return null
        val nonce = preferences.getString("nonce", null) ?: return null
        val value = preferences.getString("token", null) ?: return null
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, Base64.decode(nonce, Base64.NO_WRAP)))
        cipher.updateAAD(address.toByteArray(Charsets.UTF_8))
        return ConnectionSettings(address, cipher.doFinal(Base64.decode(value, Base64.NO_WRAP)).toString(Charsets.UTF_8))
    }

    fun save(settings: ConnectionSettings) {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key())
        cipher.updateAAD(settings.endpoint.toByteArray(Charsets.UTF_8))
        val encrypted = cipher.doFinal(settings.token.toByteArray(Charsets.UTF_8))
        check(preferences.edit().putString("endpoint", settings.endpoint)
            .putString("nonce", Base64.encodeToString(cipher.iv, Base64.NO_WRAP))
            .putString("token", Base64.encodeToString(encrypted, Base64.NO_WRAP)).commit()) {
            "The server settings could not be saved."
        }
    }
}
