package app.svyaz.node

import android.app.*
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.RingtoneManager
import android.os.Build
import android.os.Bundle
import android.view.Gravity
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.lang.ref.WeakReference

private const val RING = 6211
private const val ONGOING = 6212
private const val CHANNEL = "svyaz_calls_v1"
private const val ACTIVE_CHANNEL = "svyaz_active_calls_v1"

// Single room, like Engine.active_call(). All mutations run on the main looper.
// Never persist an answer or accept action extras on exported MainActivity.
private object Room {
    var id = ""
    var state = "idle"
    var pending: String? = null
    var screen = WeakReference<CallActivity>(null)
    var plugin = WeakReference<CallsPlugin>(null)
    var running = false

    fun intent(context: Context, action: String): PendingIntent {
        val intent = Intent(context, CallActivity::class.java)
            .setAction("${context.packageName}.$action.$id")
            .putExtra("id", id).putExtra("action", action)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        return PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE)
    }

    fun ring(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java)
        if (!manager.areNotificationsEnabled()) return
        manager.createNotificationChannel(NotificationChannel(CHANNEL, context.getString(R.string.call_channel), NotificationManager.IMPORTANCE_HIGH).apply {
            enableVibration(true)
            setSound(RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE),
                AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_NOTIFICATION_RINGTONE).build())
        })
        val answer = intent(context, "answer")
        val decline = intent(context, "decline")
        val builder = Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_svyaz)
            .setContentTitle(context.getString(R.string.call_incoming))
            .setCategory(Notification.CATEGORY_CALL)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setContentIntent(intent(context, "open"))
            .setOnlyAlertOnce(true).setOngoing(true).setTimeoutAfter(90_000)
        if (Build.VERSION.SDK_INT < 34 || manager.canUseFullScreenIntent()) {
            builder.setFullScreenIntent(intent(context, "ring"), true)
        }
        if (Build.VERSION.SDK_INT >= 31) {
            val person = Person.Builder().setName(context.getString(R.string.call_incoming)).build()
            builder.setStyle(Notification.CallStyle.forIncomingCall(person, decline, answer))
        } else {
            builder.addAction(Notification.Action.Builder(null, context.getString(R.string.call_decline), decline).build())
            builder.addAction(Notification.Action.Builder(null, context.getString(R.string.call_answer), answer).build())
        }
        manager.notify(RING, builder.build())
    }

    fun start(context: Context) {
        if (running) return
        try {
            context.startForegroundService(Intent(context, CallService::class.java))
        } catch (_: IllegalStateException) {
            // Android 12+ may prohibit starts in background. Retry on resume.
        } catch (_: SecurityException) {
            // OEM restrictions must not prevent the call itself.
        }
    }

    fun sync(context: Context, nextId: String, next: String, background: Boolean) {
        if (id == nextId && state == next) return
        context.getSystemService(NotificationManager::class.java).cancel(RING)
        screen.get()?.finish()
        pending = null
        if (state == "active") context.stopService(Intent(context, CallService::class.java))
        id = nextId
        state = next
        when (next) {
            "incoming" -> if (background) ring(context)
            "active" -> start(context)
        }
    }
}

@TauriPlugin
class CallsPlugin(private val host: Activity) : Plugin(host) {
    override fun onResume(activity: AppCompatActivity) {
        activity.getSystemService(NotificationManager::class.java).cancel(RING)
        if (Room.state == "active") Room.start(activity)
    }

    override fun onPause(activity: AppCompatActivity) {
        if (Room.state == "incoming" && Room.pending == null && !activity.isFinishing) {
            runCatching { Room.ring(activity) }
        }
    }

    override fun onDestroy(activity: AppCompatActivity) {
        if (activity.isFinishing) Room.sync(activity, "", "idle", false)
    }

    @Command
    fun syncCall(invoke: Invoke) {
        host.runOnUiThread {
            Room.plugin = WeakReference(this)
            val args = invoke.getArgs()
            try {
                val visible = (host as AppCompatActivity).lifecycle.currentState.isAtLeast(androidx.lifecycle.Lifecycle.State.RESUMED)
                Room.sync(host, args.getString("id"), args.getString("state"), !visible)
                invoke.resolve()
            } catch (_: RuntimeException) {
                invoke.reject(host.getString(R.string.call_notification_error))
            }
        }
    }

    @Command
    fun takeCallAction(invoke: Invoke) {
        host.runOnUiThread {
            val result = JSObject()
            if (invoke.getArgs().getString("id") == Room.id) {
                Room.pending?.let { result.put("action", it) }
                Room.pending = null
            }
            invoke.resolve(result)
        }
    }
}

// Only this private surface can appear above the keyguard. Opening the main
// WebView still requires unlocking; Android 12+ disallows notification trampolines
// through broadcast receivers and services.
class CallActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val id = intent.getStringExtra("id")
        val action = intent.getStringExtra("action")
        if (id != Room.id || Room.state == "idle" || (Room.state != "incoming" && action != "open")) return finish()
        if (action != "ring") return dispatch(action ?: "open")
        Room.screen = WeakReference(this)
        setShowWhenLocked(true)
        setTurnScreenOn(true)
        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            addView(TextView(context).apply { text = context.getString(R.string.call_incoming); textSize = 24f })
            addView(Button(context).apply { text = context.getString(R.string.call_answer); setOnClickListener { dispatch("answer") } })
            addView(Button(context).apply { text = context.getString(R.string.call_decline); setOnClickListener { dispatch("decline") } })
        })
    }

    private fun dispatch(action: String) {
        if (intent.getStringExtra("id") != Room.id || Room.state == "idle") return finish()
        getSystemService(NotificationManager::class.java).cancel(RING)
        val plugin = Room.plugin.get()
        if (action == "decline" && plugin?.hasListener("decline") == true) {
            plugin.triggerObject("decline", Room.id)
            return finish()
        }
        Room.pending = action
        startActivity(Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP))
        finish()
    }
}

// Only a joined call starts this service. An idle WebSocket is not a phone call.
class CallService : Service() {
    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        try {
            val manager = getSystemService(NotificationManager::class.java)
            manager.createNotificationChannel(NotificationChannel(ACTIVE_CHANNEL, getString(R.string.call_active_channel), NotificationManager.IMPORTANCE_LOW))
            val notification = Notification.Builder(this, ACTIVE_CHANNEL)
                .setSmallIcon(R.drawable.ic_stat_svyaz)
                .setContentTitle(getString(R.string.call_active)).setOngoing(true)
                .setContentIntent(Room.intent(this, "open")).build()
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(ONGOING, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_PHONE_CALL)
            } else startForeground(ONGOING, notification)
            Room.running = true
            if (Room.state != "active") stopSelf()
        } catch (_: RuntimeException) {
            stopSelf()
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        Room.running = false
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }
}
