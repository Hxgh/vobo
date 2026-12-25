package io.vobo.bridge

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.VpnService
import android.os.*
import org.json.JSONObject
import java.util.concurrent.Executors

class VoboVpn : VpnService() {
    companion object {
        const val IPC = "io.vobo.bridge.IPC"
        const val ARM = "io.vobo.bridge.ARM"
        const val START = "io.vobo.bridge.START"
        const val MSG_EVENT = 2
        private val worker = Executors.newSingleThreadExecutor()
        var current: VoboVpn? = null
            private set
        init { System.loadLibrary("vobo_desk") }
    }

    private external fun nativeInit(path: String, key: ByteArray): Boolean
    private external fun nativeRequest(body: String): String
    private external fun nativeDrop()

    private var initialized = false
    private val main = Handler(Looper.getMainLooper())
    @Volatile private var client: Messenger? = null
    @Volatile private var tun: ParcelFileDescriptor? = null
    @Volatile private var armed = false
    val engaged get() = tun != null

    private val ipc = Messenger(Handler(Looper.getMainLooper()) { msg ->
        val dest = msg.replyTo ?: return@Handler true
        val id = msg.arg1
        val body = msg.data.getString("request") ?: return@Handler true
        client = dest
        worker.execute {
            val reply = execute(body)
            runCatching {
                dest.send(Message.obtain(null, 1, id, 0).apply {
                    data = Bundle().apply { putString("reply", reply) }
                })
            }
            if (JSONObject(body).optJSONObject("command")?.has("apply") == true) settle()
        }
        true
    })

    override fun onCreate() {
        super.onCreate()
        current = this
    }

    override fun onBind(intent: Intent): IBinder? =
        if (intent.action == IPC) ipc.binder else super.onBind(intent)

    private fun execute(body: String): String = runCatching {
        if (!initialized) {
            val dir = noBackupFilesDir.resolve("core")
            val baseline = dir.resolve("assets").apply { mkdirs() }
            for (name in requireNotNull(assets.list("rules"))) {
                if (!name.endsWith(".mrs")) continue
                val file = baseline.resolve(name)
                if (!file.exists()) {
                    val tmp = baseline.resolve("$name.tmp")
                    assets.open("rules/$name").use { input ->
                        tmp.outputStream().use { output -> input.copyTo(output) }
                    }
                    check(tmp.renameTo(file))
                }
            }
            val key = dataKey(dir)
            try { initialized = nativeInit(dir.absolutePath, key) } finally { key.fill(0) }
            check(initialized)
        }
        nativeRequest(body)
    }.getOrDefault("""{"error":"VPN unavailable"}""")

    // JNI callbacks may run on Go or Tokio threads.
    fun openTun(): Int = runCatching {
        check(armed && prepare(this) == null && tun == null)
        val descriptor = requireNotNull(Builder().setSession(getString(R.string.vobo_tile_label))
            .setMtu(1500).setUnderlyingNetworks(null)
            .addAddress("172.19.0.1", 30).addAddress("fd19:19::1", 126)
            .addRoute("0.0.0.0", 0).addRoute("::", 0)
            .addDnsServer("172.19.0.2").addDnsServer("fd19:19::2")
            .establish())
        tun = descriptor
        descriptor.fd
    }.getOrDefault(-1)

    fun closeTun() {
        runCatching { tun?.close() }
        tun = null
    }

    fun event(body: String) {
        runCatching {
            client?.send(Message.obtain(null, MSG_EVENT).apply {
                data = Bundle().apply { putString("event", body) }
            })
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("vpn", "VPN", NotificationManager.IMPORTANCE_LOW))
        val open = packageManager.getLaunchIntentForPackage(packageName)?.let {
            PendingIntent.getActivity(this, 0, it, PendingIntent.FLAG_IMMUTABLE)
        }
        val notification = Notification.Builder(this, "vpn").setSmallIcon(R.drawable.vobo_tile)
            .setContentTitle(getString(R.string.vobo_tile_label)).setContentIntent(open)
            .setOngoing(true).setOnlyAlertOnce(true).build()
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(1, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else startForeground(1, notification)
        val ready = intent?.getParcelableExtra("ready", ResultReceiver::class.java)
        armed = prepare(this) == null
        if (!armed) {
            ready?.send(Activity.RESULT_CANCELED, null)
            halt()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf(startId)
            return START_NOT_STICKY
        }
        if (intent?.action == ARM) {
            ready?.send(Activity.RESULT_OK, null)
            main.postDelayed({ if (!engaged && current === this) settle() }, 90000)
        } else {
            // Android Always-On, sticky restart (null intent), or an explicit tile click.
            worker.execute {
                if (!engaged) execute("""{"command":"start"}""")
                settle()
            }
        }
        return START_STICKY
    }

    private fun settle() {
        main.post {
            if (current !== this) return@post
            if (!engaged) {
                armed = false
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
            VoboTile.refresh()
        }
    }

    fun halt() {
        worker.execute {
            if (initialized) execute("""{"command":"stop"}""")
            settle()
        }
    }

    override fun onRevoke() {
        armed = false
        halt()
    }

    override fun onDestroy() {
        current = null
        armed = false
        client = null
        worker.execute {
            if (initialized) nativeDrop()
            closeTun()
        }
        super.onDestroy()
    }
}
