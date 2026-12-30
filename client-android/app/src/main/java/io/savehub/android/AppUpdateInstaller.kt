package io.savehub.android

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import java.io.File

internal class AppUpdateInstaller(private val context: Context) {
  private val app = context.applicationContext

  fun installed(): InstalledApp {
    val info = packageInfo(app.packageManager.getPackageInfo(app.packageName, signingFlags()))
    return InstalledApp(info.packageName, info.versionName ?: "", versionCode(info), certSha256(info))
  }

  fun inspect(apk: File): ArchiveApp {
    val info = app.packageManager.getPackageArchiveInfo(apk.absolutePath, signingFlags())
      ?: throw AppUpdateException("下載的檔案不是有效的 APK")
    info.applicationInfo?.sourceDir = apk.absolutePath
    info.applicationInfo?.publicSourceDir = apk.absolutePath
    return ArchiveApp(info.packageName, info.versionName ?: "", versionCode(info), certSha256(info))
  }

  fun canRequestInstalls(): Boolean =
    Build.VERSION.SDK_INT < 26 || app.packageManager.canRequestPackageInstalls()

  fun unknownSourcesIntent(): Intent =
    Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${app.packageName}"))
      .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

  fun abandonUncommittedSessions() {
    val installer = app.packageManager.packageInstaller
    for (info in installer.mySessions) {
      if (!info.isCommitted) runCatching { installer.abandonSession(info.sessionId) }
    }
  }

  fun install(apk: File, release: AppRelease) {
    verifyDownloadedApk(apk, release)
    verifyApkIdentity(installed(), inspect(apk), release)
    if (!canRequestInstalls()) throw AppUpdateException("請先允許 SaveHub 安裝未知應用程式")
    abandonUncommittedSessions()
    val installer = app.packageManager.packageInstaller
    val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
      setAppPackageName(UPDATE_PACKAGE)
      setSize(apk.length())
    }
    val sessionId = installer.createSession(params)
    var committed = false
    try {
      installer.openSession(sessionId).use { session ->
        apk.inputStream().use { input ->
          session.openWrite("package", 0, apk.length()).use { output ->
            input.copyTo(output)
            session.fsync(output)
          }
        }
        val callback = Intent(app, AppUpdateInstallReceiver::class.java).setAction(INSTALL_ACTION)
        var flags = PendingIntent.FLAG_UPDATE_CURRENT
        if (Build.VERSION.SDK_INT >= 31) flags = flags or PendingIntent.FLAG_MUTABLE
        val pending = PendingIntent.getBroadcast(app, sessionId, callback, flags)
        session.commit(pending.intentSender)
        committed = true
      }
    } catch (error: Exception) {
      if (!committed) runCatching { installer.abandonSession(sessionId) }
      throw error
    }
  }

  private fun signingFlags(): Int =
    if (Build.VERSION.SDK_INT >= 28) PackageManager.GET_SIGNING_CERTIFICATES
    else {
      @Suppress("DEPRECATION")
      PackageManager.GET_SIGNATURES
    }

  private fun packageInfo(info: PackageInfo) = info

  private fun versionCode(info: PackageInfo): Long =
    if (Build.VERSION.SDK_INT >= 28) info.longVersionCode
    else {
      @Suppress("DEPRECATION")
      info.versionCode.toLong()
    }

  private fun certSha256(info: PackageInfo): Set<String> {
    val signatures = if (Build.VERSION.SDK_INT >= 28) {
      val signing = info.signingInfo ?: return emptySet()
      signing.apkContentsSigners
    } else {
      @Suppress("DEPRECATION")
      info.signatures
    }
    return signatures?.map { sha256Hex(it.toByteArray()) }?.toSet().orEmpty()
  }

  companion object {
    const val INSTALL_ACTION = "io.savehub.android.APP_UPDATE_INSTALL"
  }
}

class AppUpdateInstallReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    if (intent.action != AppUpdateInstaller.INSTALL_ACTION) return
    when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
      PackageInstaller.STATUS_PENDING_USER_ACTION -> {
        val confirm = if (Build.VERSION.SDK_INT >= 33) {
          intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)
        } else {
          @Suppress("DEPRECATION")
          intent.getParcelableExtra(Intent.EXTRA_INTENT)
        } ?: return
        confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(confirm)
      }
      PackageInstaller.STATUS_SUCCESS -> AppUpdateEvents.installSucceeded()
      PackageInstaller.STATUS_FAILURE_ABORTED -> AppUpdateEvents.installFailed("已取消系統安裝確認")
      else -> AppUpdateEvents.installFailed(
        intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "系統未能完成安裝"
      )
    }
  }
}

internal object AppUpdateEvents {
  @Volatile var listener: ((success: Boolean, message: String?) -> Unit)? = null

  fun installSucceeded() {
    listener?.invoke(true, "已完成安裝，請重新開啟 SaveHub")
  }

  fun installFailed(message: String) {
    listener?.invoke(false, message)
  }
}
