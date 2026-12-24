package io.zelu.bridge

import android.app.PendingIntent
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.VpnService
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService

class ZeluTile : TileService() {
    companion object {
        private var listening: ZeluTile? = null
        internal fun refresh(context: Context? = ZeluVpn.current) {
            listening?.render()
            val ctx = context?.applicationContext ?: return
            runCatching { requestListeningState(ctx, ComponentName(ctx, ZeluTile::class.java)) }
        }
    }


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
        val service = ZeluVpn.current
        val engaged = service?.engaged == true
        qsTile?.apply {
            state = if (engaged) Tile.STATE_ACTIVE else Tile.STATE_INACTIVE
            updateTile()
        }
    }

    override fun onClick() {
        if (isLocked) unlockAndRun { toggle() } else toggle()
    }

    private fun toggle() {
        val service = ZeluVpn.current
        if (service != null && service.engaged) {
            service.halt()
            return
        }
        if (VpnService.prepare(this) != null || !noBackupFilesDir.resolve("core/lkg.json").isFile) {
            openApp()
            return
        }
        val intent = Intent(this, ZeluVpn::class.java).setAction(ZeluVpn.START)
        if (runCatching { startForegroundService(intent) }.isFailure) openApp()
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
