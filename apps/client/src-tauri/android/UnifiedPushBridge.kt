package app.svyaz.node

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.appcompat.app.AppCompatActivity
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.lang.ref.WeakReference
import java.util.UUID
import org.json.JSONArray
import org.json.JSONObject
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.UnifiedPush
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

private const val WAKE_ID = 7321
private const val CHANNEL_ID = "svyaz-wake"
private fun Context.pushPrefs() = getSharedPreferences("unified_push", Context.MODE_PRIVATE)
private var bridge = WeakReference<UnifiedPushPlugin>(null)

// Connector callbacks can arrive in a process without a Tauri Activity. Keep only
// the latest pending operation until the authenticated engine acknowledges it.
class PushServiceImpl : PushService() {
    private fun current(instance: String) = instance.isNotEmpty() &&
        pushPrefs().getString("instance", null) == instance

    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        if (!current(instance)) return
        val keys = endpoint.pubKeySet ?: return failed(instance)
        val subscription = JSONObject().put("endpoint", endpoint.url)
            .put("p256dh", keys.pubKey).put("auth", keys.auth)
        pushPrefs().edit().putString("subscription", subscription.toString())
            .putString("revision", UUID.randomUUID().toString()).putString("state", "pending").apply()
        bridge.get()?.signal("publish")
    }

    private fun failed(instance: String) {
        if (current(instance)) pushPrefs().edit().putString("state", "error").apply()
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) = failed(instance)

    override fun onUnregistered(instance: String) {
        if (!current(instance)) return
        pushPrefs().edit().remove("instance").remove("subscription").putString("state", "error")
            .putString("revision", UUID.randomUUID().toString()).apply()
        bridge.get()?.signal("publish")
    }

    override fun onMessage(message: PushMessage, instance: String) {
        if (!current(instance) || !message.decrypted || message.content.size !in 1..4096) return
        val payload = runCatching { JSONObject(message.content.decodeToString()) }.getOrNull() ?: return
        if (payload.optInt("v") != 1 || payload.optString("kind") != "wake") return
        bridge.get()?.signal("wake")
        runCatching {
            val manager = getSystemService(NotificationManager::class.java)
            if (!manager.areNotificationsEnabled()) return
            manager.createNotificationChannel(NotificationChannel(CHANNEL_ID, "Фоновые уведомления", NotificationManager.IMPORTANCE_DEFAULT))
            val open = Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            val tap = PendingIntent.getActivity(this, WAKE_ID, open, PendingIntent.FLAG_IMMUTABLE)
            manager.notify(WAKE_ID, Notification.Builder(this, CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_stat_svyaz).setContentTitle("Новое сообщение")
                .setContentText("Откройте, чтобы расшифровать").setContentIntent(tap)
                .setAutoCancel(true).setOnlyAlertOnce(true).build())
        }
    }
}

@TauriPlugin
class UnifiedPushPlugin(private val host: Activity) : Plugin(host) {
    private val prefs get() = host.pushPrefs()
    private var refreshed = false

    fun signal(event: String) {
        runCatching { if (hasListener("push")) triggerObject("push", event) }
    }

    override fun onResume(activity: AppCompatActivity) {
        activity.getSystemService(NotificationManager::class.java).cancel(WAKE_ID)
        signal("publish")
    }

    private fun stop(owner: String) {
        val instance = prefs.getString("instance", null)
        prefs.edit().clear().putString("owner", owner).putString("state", "disabled")
            .putString("revision", UUID.randomUUID().toString()).apply()
        host.getSystemService(NotificationManager::class.java).cancel(WAKE_ID)
        if (instance != null) runCatching { UnifiedPush.unregister(host, instance) }
    }

    private fun enable(owner: String, chosen: String, vapid: String, available: List<String>) {
        require(available.isNotEmpty() && (chosen.isEmpty() || chosen in available))
        stop(owner)
        val instance = UUID.randomUUID().toString()
        prefs.edit().putString("instance", instance).putString("state", "pending")
            .putString("vapid", vapid)
            .putLong("started", System.currentTimeMillis()).apply()
        refreshed = true
        fun register(success: Boolean) {
            if (prefs.getString("instance", null) != instance) return
            runCatching {
                if (!success && available.size == 1) UnifiedPush.saveDistributor(host, available.single())
                else check(success)
                UnifiedPush.register(host, instance, vapid = vapid)
            }.onFailure { prefs.edit().putString("state", "error").apply() }
        }
        if (chosen.isNotEmpty()) {
            UnifiedPush.saveDistributor(host, chosen)
            register(true)
        } else UnifiedPush.tryUseCurrentOrDefaultDistributor(host) { ok ->
            if (!ok && available.size > 1) UnifiedPush.tryPickDistributor(host, ::register)
            else register(ok)
        }
    }

    @Command fun control(invoke: Invoke) = host.runOnUiThread {
        bridge = WeakReference(this)
        try {
            val args = invoke.getArgs()
            val owner = args.getString("owner")
            val action = args.getString("action")
            val mine = prefs.getString("owner", owner) == owner
            if (action == "pending") {
                val result = JSObject()
                if (mine && !refreshed && prefs.contains("instance") && !prefs.contains("revision")) {
                    refreshed = true
                    val instance = prefs.getString("instance", null)
                    if (instance != null && UnifiedPush.getAckDistributor(host) != null) {
                        runCatching { UnifiedPush.register(host, instance, vapid = prefs.getString("vapid", null)) }
                            .onFailure { prefs.edit().putString("state", "error").apply() }
                    }
                }
                if (mine && prefs.contains("revision")) {
                    result.put("revision", prefs.getString("revision", null))
                    prefs.getString("subscription", null)?.let { result.put("subscription", JSONObject(it)) }
                }
                invoke.resolve(result)
                return@runOnUiThread
            }
            if (action == "ack") {
                if (mine && prefs.getString("revision", null) == args.getString("revision")) {
                    val edit = prefs.edit()
                    val upload = prefs.contains("subscription")
                    if (args.getBoolean("ok")) edit.remove("subscription").remove("revision")
                    if (upload) edit.putString("state", if (args.getBoolean("ok")) "connected" else "error")
                    edit.apply()
                }
                invoke.resolve(JSObject())
                return@runOnUiThread
            }
            val available = UnifiedPush.getDistributors(host)
            when (action) {
                "enable" -> enable(owner, args.optString("distributor"), args.getString("vapid"), available)
                "disable" -> if (mine) stop(owner)
            }
            val selected = UnifiedPush.getSavedDistributor(host)
            val packages = host.packageManager
            val names = available.associateWith { id ->
                runCatching { packages.getApplicationLabel(packages.getApplicationInfo(id, 0)).toString() }.getOrDefault(id)
            }
            val state = prefs.getString("state", "disabled")
            val status = when {
                available.isEmpty() -> "missing"
                prefs.getString("owner", owner) != owner -> "disabled"
                state == "pending" && System.currentTimeMillis() - prefs.getLong("started", 0) > 120000 -> "error"
                state == "connected" && selected !in available -> "error"
                else -> state
            }
            invoke.resolve(JSObject().apply {
                put("state", status)
                put("distributor", names[selected] ?: "")
                put("distributors", JSONArray(names.map { (id, name) -> JSONObject().put("id", id).put("name", name) }))
            })
        } catch (_: Exception) {
            invoke.reject("Ошибка регистрации UnifiedPush")
        }
    }
}
