package io.vobo.bridge

import android.app.Activity
import android.app.StatusBarManager
import android.graphics.drawable.Icon
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.res.Configuration
import android.net.VpnService
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger
import android.os.ResultReceiver
import android.view.View
import android.view.WindowManager
import android.webkit.WebView
import androidx.activity.result.ActivityResult
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@TauriPlugin
class VoboPlugin(private val activity: Activity) : Plugin(activity) {
    private val main = Handler(Looper.getMainLooper())
    private var service: Messenger? = null
    private var bound = false
    private var themeOverride = "system"
    private var serial = 0
    private val queued = ArrayList<Invoke>()
    private val awaiting = HashMap<Int, Invoke>()
    private val responses = Messenger(Handler(Looper.getMainLooper()) { message ->
        if (message.what == VoboVpn.MSG_EVENT) {
            message.data.getString("event")?.let { nativeEvent(it) }
            return@Handler true
        }
        val invoke = awaiting.remove(message.arg1)
        val result = message.data.getString("reply")
        if (invoke != null) {
            if (result == null) invoke.reject("not_connected")
            else try { invoke.resolve(JSObject(result)) } catch (_: Exception) { invoke.reject("internal") }
        }
        true
    })

    override fun load(webView: WebView) {
        activity.runOnUiThread {
            webView.overScrollMode = View.OVER_SCROLL_NEVER
            val root = activity.findViewById<View>(android.R.id.content)
            activity.window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
            ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
                val safe = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
                val keyboard = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
                view.setPadding(safe.left, safe.top, safe.right, maxOf(safe.bottom, keyboard))
                WindowInsetsCompat.CONSUMED
            }
            onConfigurationChanged(activity.resources.configuration)
            ViewCompat.requestApplyInsets(root)
        }
    }

    private fun applySystemBars(config: Configuration = activity.resources.configuration) {
        val dark = when (themeOverride) {
            "dark" -> true
            "light" -> false
            else -> config.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
        }
        val root = activity.findViewById<View>(android.R.id.content)
        root.setBackgroundColor(if (dark) 0xff090909.toInt() else 0xfffafafa.toInt())
        WindowCompat.getInsetsController(activity.window, activity.window.decorView).apply {
            isAppearanceLightStatusBars = !dark
            isAppearanceLightNavigationBars = !dark
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        applySystemBars(newConfig)
    }

    @Command
    fun setTheme(invoke: Invoke) {
        main.post {
            val mode = invoke.getArgs().optString("mode", "system")
            themeOverride = if (mode == "dark" || mode == "light") mode else "system"
            applySystemBars()
            invoke.resolve(JSObject())
        }
    }

    private external fun nativeEvent(body: String)

    @Command
    fun moveToBack(invoke: Invoke) {
        main.post {
            activity.moveTaskToBack(true)
            invoke.resolve(JSObject())
        }
    }

    @Command
    fun addTile(invoke: Invoke) {
        main.post {
            val sbm = activity.getSystemService(StatusBarManager::class.java)
            if (sbm == null) {
                invoke.reject("internal")
                return@post
            }
            val component = ComponentName(activity, VoboTile::class.java)
            val label = activity.getString(R.string.vobo_tile_label)
            val icon = Icon.createWithResource(activity, R.drawable.vobo_tile)
            runCatching {
                sbm.requestAddTileService(component, label, icon, activity.mainExecutor) { result ->
                    val status = when (result) {
                        StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_ADDED -> "added"
                        StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_ALREADY_ADDED -> "already_added"
                        else -> "dismissed"
                    }
                    invoke.resolve(JSObject().put("status", status))
                }
            }.onFailure { invoke.reject("internal") }
        }
    }

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            service = Messenger(binder)
            queued.toList().also { queued.clear() }.forEach(::send)
        }
        override fun onServiceDisconnected(name: ComponentName) = release()
        override fun onBindingDied(name: ComponentName) = release()
        override fun onNullBinding(name: ComponentName) = release()
    }

    private fun release() {
        service = null
        if (bound) {
            bound = false
            runCatching { activity.unbindService(connection) }
        }
        queued.forEach { it.reject("not_connected") }
        queued.clear()
        awaiting.values.forEach { it.reject("not_connected") }
        awaiting.clear()
    }

    private fun send(invoke: Invoke) {
        val target = service ?: return invoke.reject("not_connected")
        val id = ++serial
        val request = Message.obtain(null, 1, id, 0)
        request.replyTo = responses
        request.data = Bundle().apply { putString("request", invoke.getArgs().getJSONObject("request").toString()) }
        awaiting[id] = invoke
        try { target.send(request) } catch (_: Exception) { release(); return }
        main.postDelayed({ awaiting.remove(id)?.reject("not_connected") }, 90_000)
    }

    private fun arm(invoke: Invoke) {
        // Establish the tunnel only after the service has entered the foreground.
        val ready = object : ResultReceiver(main) {
            override fun onReceiveResult(resultCode: Int, resultData: Bundle?) {
                if (resultCode == Activity.RESULT_OK) connect(invoke) else invoke.reject("vpn_permission")
            }
        }
        runCatching { activity.startForegroundService(Intent(activity, VoboVpn::class.java)
            .setAction(VoboVpn.ARM).putExtra("ready", ready)) }.onFailure { invoke.reject("vpn_permission") }
    }

    private fun connect(invoke: Invoke) {
        if (service != null) return send(invoke)
        queued.add(invoke)
        val intent = Intent(activity, VoboVpn::class.java).setAction(VoboVpn.IPC)
        try {
            if (!bound) bound = activity.bindService(intent, connection, Context.BIND_AUTO_CREATE)
            if (!bound) release()
        } catch (_: Exception) { release() }
        main.postDelayed({
            if (service == null && queued.remove(invoke)) {
                invoke.reject("not_connected")
                if (queued.isEmpty()) release()
            }
        }, 8_000)
    }

    @Command
    fun request(invoke: Invoke) {
        main.post {
            val args = invoke.getArgs()
            if (!args.optBoolean("launch")) {
                connect(invoke)
                return@post
            }
            val permission = VpnService.prepare(activity)
            if (permission == null) arm(invoke)
            else startActivityForResult(invoke, permission, "vpnResult")
        }
    }

    @ActivityCallback
    private fun vpnResult(invoke: Invoke, result: ActivityResult) {
        if (result.resultCode == Activity.RESULT_OK) arm(invoke) else invoke.reject("vpn_permission")
    }

    @Suppress("DEPRECATION", "OVERRIDE_DEPRECATION")
    override fun onDestroy() { release() }
}
