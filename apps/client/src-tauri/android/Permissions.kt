package app.svyaz.node

import android.Manifest.permission.*
import android.app.Activity
import android.app.NotificationManager
import android.content.Intent
import android.content.Context
import android.content.res.Configuration
import java.util.Locale
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import android.view.View
import android.webkit.*
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

// Avoid recreating the Activity and losing the current WebView on language changes.
internal fun Context.uiString(id: Int): String {
    val language = getSharedPreferences("svyaz_ui", Context.MODE_PRIVATE).getString("language", null)
        ?: return getString(id)
    val config = Configuration(resources.configuration)
    config.setLocale(Locale.forLanguageTag(language))
    return createConfigurationContext(config).getString(id)
}

@TauriPlugin
class PermissionsPlugin(activity: Activity) : Plugin(activity) {
    @Command
    fun setLanguage(invoke: Invoke) {
        val language = invoke.getArgs().optString("language")
        host.getSharedPreferences("svyaz_ui", Context.MODE_PRIVATE).edit()
            .putString("language", language.takeIf { it == "ru" || it == "en" }).apply()
        invoke.resolve()
    }
    private val host = activity as MainActivity
    private val asked = host.getSharedPreferences("permission_requests", Activity.MODE_PRIVATE)
    private val manager = host.getSystemService(NotificationManager::class.java)
    private val packageUri = Uri.parse("package:${host.packageName}")
    private var requesting = false

    override fun load(webView: WebView) {
        // Tauri invokes load after Wry installs its chrome client.
        val original = webView.webChromeClient ?: WebChromeClient()
        webView.webChromeClient = CaptureClient(original, ::request)
    }

    private fun granted(name: String) = host.checkSelfPermission(name) == PackageManager.PERMISSION_GRANTED

    private fun runtime(name: String) = when {
        granted(name) -> "granted"
        host.shouldShowRequestPermissionRationale(name) -> "denied"
        asked.getBoolean(name, false) -> "permanently_denied"
        else -> "prompt"
    }

    private fun status(): JSObject {
        val notifications = when {
            Build.VERSION.SDK_INT >= 33 && !granted(POST_NOTIFICATIONS) -> runtime(POST_NOTIFICATIONS)
            manager.areNotificationsEnabled() -> "granted"
            else -> "denied"
        }
        val power = host.getSystemService(PowerManager::class.java)
        val full = Build.VERSION.SDK_INT < 34 || manager.canUseFullScreenIntent()
        return JSObject().apply {
            put("camera", runtime(CAMERA))
            put("microphone", runtime(RECORD_AUDIO))
            put("notifications", notifications)
            put("fullScreenIntent", if (full) "granted" else "denied")
            put("batteryOptimization", if (power.isIgnoringBatteryOptimizations(host.packageName)) "granted" else "denied")
        }
    }

    // Wry has one ActivityResult launcher. Concurrent requests must never replace
    // an outstanding callback. Re-check the OS even on an empty result map.
    private fun request(names: List<String>, done: (Boolean) -> Unit) {
        val missing = names.filterNot(::granted)
        if (missing.isEmpty()) return done(true)
        if (requesting || host.isDestroyed || host.isFinishing) return done(false)
        requesting = true
        try {
            host.requestPermissions(missing.toTypedArray()) { accepted ->
                requesting = false
                val editor = asked.edit()
                missing.forEach { editor.putBoolean(it, true) }
                editor.apply()
                done(accepted == true && names.all(::granted))
            }
        } catch (_: RuntimeException) {
            requesting = false
            done(false)
        }
    }

    @Command
    fun getPermissionsStatus(invoke: Invoke) = invoke.resolve(status())

    @Command
    fun requestPermission(invoke: Invoke) {
        host.runOnUiThread {
            val kind = invoke.getArgs().getString("kind")
            if (status().getString(kind) == "granted") return@runOnUiThread invoke.resolve(status())
            val name = when (kind) {
                "camera" -> CAMERA
                "microphone" -> RECORD_AUDIO
                "notifications" -> if (Build.VERSION.SDK_INT >= 33 && !granted(POST_NOTIFICATIONS)) POST_NOTIFICATIONS else null
                else -> null
            }
            if (name == null) settings(invoke, kind, true)
            else request(listOf(name)) { invoke.resolve(status()) }
        }
    }

    @Command
    fun openPermissionSettings(invoke: Invoke) {
        host.runOnUiThread { settings(invoke, invoke.getArgs().getString("kind"), false) }
    }

    // A settings launch returns the current snapshot. Refresh on resume.
    private fun settings(invoke: Invoke, kind: String, direct: Boolean) {
        val choices = mutableListOf<Intent>()
        when (kind) {
            "notifications" -> choices.add(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                .putExtra(Settings.EXTRA_APP_PACKAGE, host.packageName))
            "fullScreenIntent" -> if (Build.VERSION.SDK_INT >= 34) {
                choices.add(Intent(Settings.ACTION_MANAGE_APP_USE_FULL_SCREEN_INTENT, packageUri))
            }
            "batteryOptimization" -> {
                if (direct) choices.add(Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, packageUri))
                choices.add(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
            }
            "camera", "microphone" -> Unit
            else -> return invoke.reject(host.uiString(R.string.permission_unknown))
        }
        choices.add(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, packageUri))
        for (intent in choices) {
            if (runCatching { host.startActivity(intent) }.isSuccess) return invoke.resolve(status())
        }
        invoke.reject(host.uiString(R.string.permission_unavailable))
    }
}

private class CaptureClient(
    private val original: WebChromeClient,
    private val requestOs: (List<String>, (Boolean) -> Unit) -> Unit
) : WebChromeClient() {
    private var pending: PermissionRequest? = null

    override fun onPermissionRequest(request: PermissionRequest) {
        val origin = request.origin.toString().removeSuffix("/")
        val trusted = origin == "http://tauri.localhost" ||
            (BuildConfig.DEBUG && origin == "http://localhost:5179")
        val resources = request.resources
        if (!trusted || resources.isEmpty() || pending != null) return request.deny()
        val names = resources.map {
            when (it) {
                PermissionRequest.RESOURCE_VIDEO_CAPTURE -> CAMERA
                PermissionRequest.RESOURCE_AUDIO_CAPTURE -> RECORD_AUDIO
                else -> return request.deny()
            }
        }
        pending = request
        requestOs(names) { allowed ->
            if (pending === request) {
                pending = null
                if (allowed) request.grant(resources) else request.deny()
            }
        }
    }

    override fun onPermissionRequestCanceled(request: PermissionRequest) {
        if (pending === request) pending = null
    }

    override fun onShowFileChooser(view: WebView, callback: ValueCallback<Array<Uri>>, params: FileChooserParams) =
        original.onShowFileChooser(view, callback, params)
    override fun onJsAlert(view: WebView, url: String, message: String, result: JsResult) =
        original.onJsAlert(view, url, message, result)
    override fun onJsConfirm(view: WebView, url: String, message: String, result: JsResult) =
        original.onJsConfirm(view, url, message, result)
    override fun onJsPrompt(view: WebView, url: String, message: String, default: String?, result: JsPromptResult) =
        original.onJsPrompt(view, url, message, default, result)
    override fun onShowCustomView(view: View, callback: CustomViewCallback) = original.onShowCustomView(view, callback)
    override fun onHideCustomView() = original.onHideCustomView()
    override fun onReceivedTitle(view: WebView, title: String?) = original.onReceivedTitle(view, title)
    override fun getDefaultVideoPoster() = original.defaultVideoPoster
    override fun onConsoleMessage(message: ConsoleMessage) = original.onConsoleMessage(message)
}
