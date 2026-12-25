package io.vobo.bridge

import android.app.PendingIntent
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.VpnService
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import java.util.concurrent.Executors

class VoboTile : TileService() {
    companion object {
        private var listening: VoboTile? = null
        private val checker = Executors.newSingleThreadExecutor()
        internal fun refresh(context: Context? = VoboVpn.current) {
            listening?.render()
            val ctx = context?.applicationContext ?: return
            runCatching { requestListeningState(ctx, ComponentName(ctx, VoboTile::class.java)) }
        }
        init { System.loadLibrary("vobo_desk") }
    }

    private external fun nativeCanResume(path: String, key: ByteArray): Boolean
    private val main = Handler(Looper.getMainLooper())

    override fun onStartListening() {
        listening = this
        render()
    }

    override fun onStopListening() {
        if (listening === this) listening = null
    }

    override fun onDestroy() {
        onStopListening()
        super.onDestroy()
    }

    private fun render() {
        val service = VoboVpn.current
        val engaged = service?.engaged == true
        val pending = !engaged && service?.pending == true && !service.shuttingDown
        qsTile?.apply {
            state = if (engaged || pending) Tile.STATE_ACTIVE else Tile.STATE_INACTIVE
            subtitle = getString(
                when {
                    engaged -> R.string.vobo_tile_on
                    pending -> R.string.vobo_tile_connecting
                    else -> R.string.vobo_tile_off
                }
            )
            updateTile()
        }
    }

    override fun onClick() {
        if (isLocked) unlockAndRun { toggle() } else toggle()
    }

    private fun toggle() {
        val service = VoboVpn.current
        if (service != null && service.shuttingDown) return
        if (service != null && (service.engaged || service.pending)) {
            service.halt()
            return
        }
        if (VpnService.prepare(this) != null) {
            openApp()
            return
        }
        val appCtx = applicationContext
        val dir = noBackupFilesDir.resolve("core")
        checker.execute {
            val key = readExistingDataKey(dir)
            val canResume = if (key != null) {
                try {
                    nativeCanResume(dir.absolutePath, key)
                } finally {
                    key.fill(0)
                }
            } else {
                false
            }
            main.post {
                if (!canResume) {
                    openApp()
                    return@post
                }
                val intent = Intent(appCtx, VoboVpn::class.java).setAction(VoboVpn.START)
                if (runCatching { appCtx.startForegroundService(intent) }.isFailure) openApp()
            }
        }
    }

    @Suppress("DEPRECATION")
    private fun openApp() {
        val intent = packageManager.getLaunchIntentForPackage(packageName) ?: return
        if (Build.VERSION.SDK_INT >= 34) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE))
        } else {
            startActivityAndCollapse(intent)
        }
    }
}
