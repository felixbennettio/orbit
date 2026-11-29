package dev.orbit.pi.remote

import android.app.Activity
import android.app.AlertDialog
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Spinner
import android.widget.TextView
import java.util.concurrent.Executors
import java.net.HttpURLConnection

class MainActivity : Activity() {
    private val ui = Handler(Looper.getMainLooper())
    private val network = Executors.newFixedThreadPool(3)
    private lateinit var credentials: CredentialStore
    private var settings: ConnectionSettings? = null
    private var selection: Session? = null
    private var visible = false
    private var generation = 0
    private var cursor = 0L
    private var active = true
    private var submitting = false
    private var previousKind = ""
    private var pollConnection: HttpURLConnection? = null
    private lateinit var header: TextView
    private lateinit var status: TextView
    private lateinit var body: LinearLayout
    private var chat: TextView? = null
    private var approvalBox: LinearLayout? = null
    private var composer: EditText? = null
    private var transcriptScroll: ScrollView? = null

    private data class Session(val id: String, val label: String, val active: Boolean)

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        credentials = CredentialStore(getSharedPreferences("orbit.remote", MODE_PRIVATE))
        settings = runCatching { credentials.read() }.getOrNull()
        listScreen()
    }

    override fun onStart() {
        super.onStart()
        visible = true
        update()
    }

    override fun onStop() {
        visible = false
        cancelUpdates()
        super.onStop()
    }

    override fun onDestroy() {
        network.shutdownNow()
        super.onDestroy()
    }

    @Deprecated("Platform back navigation for the activity's two screens")
    override fun onBackPressed() {
        if (selection == null) super.onBackPressed() else listScreen()
    }

    private fun container(): LinearLayout = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
    private fun px(dp: Int) = (dp * resources.displayMetrics.density).toInt()
    private fun text(label: String, size: Float = 16f) = TextView(this).apply { text = label; textSize = size }
    private fun button(label: String, action: () -> Unit) = Button(this).apply {
        text = label
        setOnClickListener { action() }
    }

    private fun base(title: String, nav: String, navigate: () -> Unit) {
        val page = container().apply { setPadding(px(16), px(12), px(16), px(12)) }
        header = text(title, 25f).also { page.addView(it) }
        status = text("", 14f).also { page.addView(it) }
        page.addView(button(nav, navigate))
        body = container()
        page.addView(body, LinearLayout.LayoutParams(-1, 0, 1f))
        setContentView(page)
    }

    private fun listScreen() {
        cancelUpdates()
        selection = null
        chat = null
        composer = null
        approvalBox = null
        transcriptScroll = null
        base("Orbit Remote", "Server settings", ::editSettings)
        if (settings == null) status.text = "Enter the HTTPS address of your Orbit service."
        if (visible) update()
    }

    private fun transcriptScreen(session: Session) {
        cancelUpdates()
        selection = session
        cursor = 0
        previousKind = ""
        active = session.active
        submitting = false
        base(session.label, "All sessions", ::listScreen)
        val output = text("").apply { setTextIsSelectable(true) }
        chat = output
        val scroll = ScrollView(this).apply { addView(output) }
        transcriptScroll = scroll
        body.addView(scroll, LinearLayout.LayoutParams(-1, 0, 1f))
        approvalBox = container().also { body.addView(it) }
        val draft = EditText(this).apply {
            hint = "Message Orbit"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
            maxLines = 4
        }
        composer = draft
        body.addView(draft)
        val actions = LinearLayout(this)
        val deliveries = listOf("Send", "Queue", "Steer")
        val picker = Spinner(this).apply {
            adapter = ArrayAdapter(this@MainActivity, android.R.layout.simple_spinner_dropdown_item, deliveries)
            contentDescription = "Message delivery"
        }
        actions.addView(picker)
        actions.addView(button("Submit") {
            val message = draft.text.toString()
            if (message.isNotBlank()) send(listOf("prompt", "queue", "steer")[picker.selectedItemPosition], message)
        })
        actions.addView(button("Stop") { send("stop") })
        body.addView(actions)
        if (visible) update()
    }

    private fun editSettings() {
        val fields = container().apply { setPadding(px(20), 0, px(20), 0) }
        val address = EditText(this).apply {
            hint = "https://orbit.example.net"
            setSingleLine()
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setText(settings?.endpoint.orEmpty())
        }
        val token = EditText(this).apply {
            hint = "Access token"
            setSingleLine()
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
        }
        fields.addView(address)
        fields.addView(token)
        val dialog = AlertDialog.Builder(this).setTitle("Server settings").setView(fields)
            .setNegativeButton("Cancel", null).setPositiveButton("Save", null).create()
        dialog.setOnShowListener {
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
                val next = ConnectionSettings(address.text.toString().trim(), token.text.toString().trim())
                runCatching { RemoteApi(next); credentials.save(next) }
                    .onSuccess { settings = next; dialog.dismiss(); listScreen() }
                    .onFailure { token.error = "Enter a valid HTTPS address and access token." }
            }
        }
        dialog.show()
    }

    private fun cancelUpdates() {
        generation++
        // Invalidate queued callbacks. An already running call has a bounded read timeout.
        pollConnection = null
    }

    private fun update() {
        val api = settings?.let { RemoteApi(it) } ?: return
        val current = generation
        val selected = selection
        val after = cursor
        network.execute {
            val fetched = runCatching {
                if (selected == null) api.sessions() else api.events(selected.id, after) { }
            }
            ui.post {
                if (!visible || current != generation) return@post
                var delay = if (selected == null) 3_000L else 0L
                fetched.onSuccess { data ->
                    status.text = ""
                    if (selected == null) {
                        body.removeAllViews()
                        val list = container()
                        val sessions = data.getJSONArray("sessions")
                        for (index in 0 until sessions.length()) {
                            val row = sessions.getJSONObject(index)
                            val session = Session(row.getString("id"), row.getString("label"), row.getBoolean("active"))
                            val title = if (session.active) session.label else "${session.label} · Ended"
                            list.addView(button(title) { transcriptScreen(session) })
                        }
                        if (sessions.length() == 0) list.addView(text("Open a managed session in Orbit."))
                        body.addView(ScrollView(this).apply { addView(list) })
                    } else {
                        val rows = data.getJSONArray("events")
                        val reset = data.getBoolean("reset")
                        val content = StringBuilder()
                        if (reset) {
                            chat?.text = "Showing the most recent output.\n"
                            previousKind = ""
                        }
                        for (index in 0 until rows.length()) {
                            val row = rows.getJSONObject(index)
                            val kind = row.getString("kind")
                            if (kind != "assistant" || previousKind != kind) {
                                val label = when (kind) { "assistant" -> "Pi"; "user" -> "You"; else -> kind.replaceFirstChar { it.uppercase() } }
                                content.append("\n\n").append(label).append('\n')
                            }
                            content.append(row.getString("text"))
                            previousKind = kind
                        }
                        if (content.isNotEmpty()) {
                            val viewport = transcriptScroll
                            val atBottom = viewport?.canScrollVertically(1) == false
                            val combined = (chat?.text?.toString().orEmpty() + content)
                            chat?.text = if (combined.length <= 250_000) combined else "Showing the most recent output.\n" + combined.takeLast(240_000)
                            if (atBottom) viewport?.post { viewport.fullScroll(ScrollView.FOCUS_DOWN) }
                        }
                        cursor = data.getLong("cursor")
                        active = data.getBoolean("active")
                        renderApproval(data.optJSONObject("approval"))
                        if (!active) { status.text = "Session ended"; return@post }
                        if (cursor == 0L) delay = 1_000L
                    }
                }.onFailure { error ->
                    status.text = error.message ?: "Could not connect to Orbit."
                    if (error is ServerError && error.status == 404 && selected != null) {
                        active = false
                        approvalBox?.removeAllViews()
                        return@post
                    }
                    delay = 2_000
                }
                ui.postDelayed({ if (visible && current == generation) update() }, delay)
            }
        }
    }

    private fun renderApproval(approval: org.json.JSONObject?) {
        val box = approvalBox ?: return
        box.removeAllViews()
        approval ?: return
        val id = approval.getString("id")
        val title = approval.getString("title")
        box.addView(text("Permission requested", 18f))
        box.addView(ScrollView(this).apply {
            layoutParams = LinearLayout.LayoutParams(-1, px(96))
            addView(text(title).apply { setTextIsSelectable(true) })
        })
        val choices = LinearLayout(this)
        if (approval.getBoolean("deny")) choices.addView(button("Deny") { send("deny", approvalId = id) })
        if (approval.getBoolean("allow")) choices.addView(button("Allow once") {
            AlertDialog.Builder(this).setTitle("Allow this action once?").setMessage(title)
                .setNegativeButton("Cancel", null)
                .setPositiveButton("Allow once") { _, _ -> send("approve", approvalId = id) }.show()
        })
        box.addView(choices)
    }

    private fun send(action: String, message: String? = null, approvalId: String? = null) {
        val session = selection ?: return
        val api = settings?.let { RemoteApi(it) } ?: return
        if (submitting || !active) return
        submitting = true
        val expected = generation
        network.execute {
            val outcome = runCatching { api.send(session.id, action, message, approvalId) }
            ui.post {
                if (selection?.id != session.id || expected != generation) return@post
                submitting = false
                outcome.onSuccess {
                    if (message != null && composer?.text?.toString() == message) composer?.setText("")
                }.onFailure { status.text = it.message ?: "Action failed." }
            }
        }
    }
}
