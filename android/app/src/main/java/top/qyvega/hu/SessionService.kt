package top.qyvega.hu

import android.app.*
import android.content.Context
import android.content.Intent
import android.os.IBinder
import java.lang.ref.WeakReference

class SessionService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val session = owner?.get()
        if (session == null || intent?.action == STOP && intent.getStringExtra("id") == session.id) {
            session?.end()
            stopSelf()
            return START_NOT_STICKY
        }
        val opts = Preferences(this)
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel(CHANNEL, opts.t("远程桌面"), NotificationManager.IMPORTANCE_LOW))
        val immutable = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        val open = PendingIntent.getActivity(this, 0, Intent(this,MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP), immutable)
        val stop = PendingIntent.getService(this, 1, Intent(this, SessionService::class.java)
            .setAction(STOP).putExtra("id",session.id), immutable)
        val notification = Notification.Builder(this,CHANNEL)
            .setSmallIcon(R.drawable.screen).setOngoing(true)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setContentTitle(opts.t("屏幕共享进行中"))
            .setContentText(opts.t("点按返回远程桌面"))
            .setContentIntent(open)
            .addAction(Notification.Action.Builder(null,opts.t("断开连接"),stop).build()).build()
        startForeground(201,notification)
        return START_NOT_STICKY
    }

    companion object {
        private const val CHANNEL = "remote"
        private const val STOP = "top.qyvega.hu.END"
        private var owner: WeakReference<RemoteSession>? = null
        internal fun start(context: Context, session: RemoteSession) {
            owner = WeakReference(session)
            context.startForegroundService(Intent(context, SessionService::class.java))
        }
        internal fun finish(context: Context, session: RemoteSession) {
            if (owner?.get() !== session) return
            owner = null
            context.stopService(Intent(context,SessionService::class.java))
        }
    }
}
