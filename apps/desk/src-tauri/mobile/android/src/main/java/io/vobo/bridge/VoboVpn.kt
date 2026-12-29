package io.vobo.bridge

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.VpnService
import android.os.*
import android.widget.Toast
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong

class VoboVpn : VpnService() {
    companion object {
        const val IPC = "io.vobo.bridge.IPC"
        const val ARM = "io.vobo.bridge.ARM"
        const val START = "io.vobo.bridge.START"
        private const val STOP = "io.vobo.bridge.STOP"
        const val MSG_EVENT = 2
        private val worker = Executors.newSingleThreadExecutor()
        var current: VoboVpn? = null
            private set
        init { System.loadLibrary("vobo_desk") }
    }

    private external fun nativeInit(path: String, key: ByteArray): Boolean
    private external fun nativeRequest(body: String): String
    private external fun nativeNetworkChanged()
    private external fun nativeDrop()

    private var initialized = false
    private val main = Handler(Looper.getMainLooper())
    private val generation = AtomicLong(0L)
    private val networks by lazy { getSystemService(ConnectivityManager::class.java) }
    @Volatile private var client: Messenger? = null
    @Volatile private var tun: ParcelFileDescriptor? = null
    @Volatile private var armed = false
    @Volatile private var starting = false
    @Volatile private var stopping = false
    @Volatile private var revoked = false
    @Volatile private var tunnelReady = false
    @Volatile private var inFlightStart = false
    @Volatile private var toastedGen = -1L
    @Volatile private var activeNetwork: Network? = null
    @Volatile private var declaredUnderlying: Network? = null
    private var lastNetworkHandle: Long? = null
    private var networkRegistered = false

    val engaged: Boolean get() = !stopping && !revoked && tun != null && tunnelReady
    val pending: Boolean get() = !stopping && !revoked && starting
    val shuttingDown: Boolean get() = stopping

    private val flushTask = Runnable {
        val gen = generation.get()
        // Serialize with native requests, including a VPN start still in progress.
        worker.execute {
            if (gen != generation.get() || current !== this || !initialized || !engaged) return@execute
            updateUnderlying(activeNetwork)
            runCatching { nativeNetworkChanged() }
        }
    }

    private val physicalChanges = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(net: Network) {
            activeNetwork = net
            if (lastNetworkHandle != net.networkHandle) {
                lastNetworkHandle = net.networkHandle
                scheduleNetworkRefresh()
            }
        }
        override fun onLost(net: Network) {
            if (activeNetwork == net) {
                activeNetwork = null
                lastNetworkHandle = null
                scheduleNetworkRefresh()
            }
        }
        override fun onLinkPropertiesChanged(net: Network, linkProperties: LinkProperties) {
            if (activeNetwork == net) {
                scheduleNetworkRefresh()
            }
        }
        override fun onCapabilitiesChanged(net: Network, capabilities: NetworkCapabilities) {
            if (activeNetwork == null) {
                activeNetwork = net
                lastNetworkHandle = net.networkHandle
                scheduleNetworkRefresh()
            }
        }
    }

    private fun scheduleNetworkRefresh() {
        main.removeCallbacks(flushTask)
        main.postDelayed(flushTask, 300L)
    }

    private fun updateUnderlying(network: Network?) {
        if (!engaged || network == declaredUnderlying) return
        // null follows the system default; never pass an empty array (declares offline).
        if (runCatching { setUnderlyingNetworks(network?.let { arrayOf(it) }) }.getOrDefault(false)) {
            declaredUnderlying = network
        } else if (network != null && runCatching { setUnderlyingNetworks(null) }.getOrDefault(false)) {
            declaredUnderlying = null
        }
    }

    private fun commandKind(body: String): String? = runCatching {
        val cmd = JSONObject(body).opt("command")
        when (cmd) {
            is String -> if (cmd == "start" || cmd == "stop") cmd else null
            is JSONObject -> when {
                cmd.has("connect_vpn") -> "connect_vpn"
                cmd.has("apply") -> "apply"
                else -> null
            }
            else -> null
        }
    }.getOrNull()

    private fun hasError(reply: String): Boolean = runCatching {
        JSONObject(reply).has("error")
    }.getOrDefault(true)

    private fun showConnectFailureOnce(gen: Long) {
        main.post {
            if (current !== this || toastedGen == gen || gen != generation.get()) return@post
            toastedGen = gen
            Toast.makeText(this, R.string.vobo_connect_failed, Toast.LENGTH_SHORT).show()
        }
    }

    private val ipc = Messenger(Handler(Looper.getMainLooper()) { msg ->
        val dest = msg.replyTo ?: return@Handler true
        val id = msg.arg1
        val body = msg.data.getString("request") ?: return@Handler true
        client = dest
        val kind = commandKind(body)
        val isConnect = kind == "start" || kind == "connect_vpn"
        val gen = if (isConnect && !stopping && !revoked && !engaged) {
            starting = true
            VoboTile.refresh(this)
            generation.get()
        } else {
            generation.get()
        }
        worker.execute {
            val reply = execute(body)
            runCatching {
                dest.send(Message.obtain(null, 1, id, 0).apply {
                    data = Bundle().apply { putString("reply", reply) }
                })
            }
            if (isConnect || kind == "apply" || kind == "stop") {
                val failed = hasError(reply)
                if (kind == "stop") {
                    tunnelReady = false
                    starting = false
                    inFlightStart = false
                } else if (gen == generation.get() && !stopping && !revoked) {
                    tunnelReady = if (failed) tun != null && tunnelReady else tun != null
                    starting = false
                    inFlightStart = false
                    if (failed && isConnect) showConnectFailureOnce(gen)
                }
                settle(gen)
            }
        }
        true
    })

    override fun onCreate() {
        super.onCreate()
        current = this
        runCatching {
            val request = NetworkRequest.Builder()
                .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build()
            networks.registerBestMatchingNetworkCallback(request, physicalChanges, main)
            networkRegistered = true
        }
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
            val key = readExistingDataKey(dir)
            try { initialized = nativeInit(dir.absolutePath, key ?: ByteArray(0)) } finally { key?.fill(0) }
            check(initialized)
        }
        nativeRequest(body)
    }.getOrDefault("""{"error":"VPN unavailable"}""")

    // JNI callbacks may run on Go or Tokio threads.
    fun openTun(): Int = runCatching {
        check(!stopping && !revoked && armed && prepare(this) == null && tun == null)
        val network = activeNetwork
        val descriptor = requireNotNull(Builder().setSession(getString(R.string.vobo_tile_label))
            .setMtu(1500).setUnderlyingNetworks(network?.let { arrayOf(it) })
            .addAddress("172.19.0.1", 30).addAddress("fd19:19::1", 126)
            .addRoute("0.0.0.0", 0).addRoute("::", 0)
            .addDnsServer("172.19.0.2").addDnsServer("fd19:19::2")
            .establish())
        declaredUnderlying = network
        tun = descriptor
        descriptor.fd
    }.getOrElse {
        showConnectFailureOnce(generation.get())
        -1
    }

    fun closeTun() {
        tunnelReady = false
        declaredUnderlying = null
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

    private fun buildNotification(): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("vpn", "VPN", NotificationManager.IMPORTANCE_LOW).apply {
            setSound(null, null)
            enableVibration(false)
            setShowBadge(false)
        })
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        val open = packageManager.getLaunchIntentForPackage(packageName)?.let {
            PendingIntent.getActivity(this, 0, it, flags)
        }
        val stop = PendingIntent.getService(this, 1, Intent(this, VoboVpn::class.java).setAction(STOP), flags)
        return Notification.Builder(this, "vpn")
            .setSmallIcon(R.drawable.vobo_tile)
            .setContentTitle(getString(R.string.vobo_tile_label))
            .setContentIntent(open)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .setCategory(Notification.CATEGORY_SERVICE)
            .addAction(Notification.Action.Builder(null, getString(R.string.vobo_disconnect), stop).build())
            .build()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == STOP) {
            halt()
            return START_NOT_STICKY
        }
        val notification = buildNotification()
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(1, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else startForeground(1, notification)
        val ready = intent?.getParcelableExtra("ready", ResultReceiver::class.java)
        if (prepare(this) != null) {
            armed = false
            revoked = true
            starting = false
            inFlightStart = false
            ready?.send(Activity.RESULT_CANCELED, null)
            halt()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf(startId)
            return START_NOT_STICKY
        }
        if (intent?.action == START && (engaged || inFlightStart) && !stopping && !revoked) {
            VoboTile.refresh(this)
            return START_STICKY
        }
        revoked = false
        stopping = false
        armed = true
        starting = true
        val gen = generation.incrementAndGet()
        if (intent?.action == ARM) {
            ready?.send(Activity.RESULT_OK, null)
            main.postDelayed({
                if (current === this && generation.get() == gen && !engaged) {
                    starting = false
                    settle(gen)
                }
            }, 90_000)
        } else {
            // Android Always-On, sticky restart (null intent), or an explicit tile click.
            inFlightStart = true
            VoboTile.refresh(this)
            worker.execute {
                if (generation.get() != gen || stopping || revoked) return@execute
                val reply = if (!engaged) execute("""{"command":"start"}""") else "{}"
                if (generation.get() != gen || stopping || revoked) return@execute
                val failed = hasError(reply) || tun == null
                inFlightStart = false
                starting = false
                if (failed) {
                    tunnelReady = false
                    showConnectFailureOnce(gen)
                    halt()
                } else {
                    tunnelReady = true
                    settle(gen)
                }
            }
        }
        return START_STICKY
    }

    private fun settle(expectedGen: Long) {
        main.post {
            if (current !== this || expectedGen != generation.get()) return@post
            if (!engaged && !starting) {
                armed = false
                stopping = false
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
            VoboTile.refresh(this)
        }
    }

    @Synchronized
    fun halt() {
        if (stopping) return
        val haltGen = generation.incrementAndGet()
        stopping = true
        armed = false
        starting = false
        inFlightStart = false
        tunnelReady = false
        VoboTile.refresh(this)
        worker.execute {
            if (initialized) execute("""{"command":"stop"}""")
            closeTun()
            main.post {
                if (current !== this || haltGen != generation.get()) return@post
                stopping = false
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
                VoboTile.refresh(this)
            }
        }
    }

    override fun onRevoke() {
        revoked = true
        armed = false
        tunnelReady = false
        starting = false
        inFlightStart = false
        halt()
    }

    override fun onDestroy() {
        main.removeCallbacks(flushTask)
        if (networkRegistered) {
            runCatching { networks.unregisterNetworkCallback(physicalChanges) }
            networkRegistered = false
        }
        if (current === this) current = null
        generation.incrementAndGet()
        stopping = true
        armed = false
        starting = false
        inFlightStart = false
        tunnelReady = false
        client = null
        VoboTile.refresh(this)
        worker.execute {
            if (initialized) nativeDrop()
            closeTun()
        }
        super.onDestroy()
    }
}
