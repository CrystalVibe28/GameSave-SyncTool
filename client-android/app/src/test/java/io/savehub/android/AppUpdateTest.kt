package io.savehub.android

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

class AppUpdateTest {
  private val sampleDigest = "a".repeat(64)
  private val cert = UPDATE_RELEASE_CERT_SHA256

  private fun asset(
    name: String = UPDATE_APK_NAME,
    size: Long = 12,
    digest: String? = "sha256:$sampleDigest",
    url: String = "https://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/$UPDATE_APK_NAME",
    state: String = "uploaded"
  ) = JSONObject()
    .put("name", name)
    .put("size", size)
    .put("state", state)
    .put("browser_download_url", url)
    .also { if (digest != null) it.put("digest", digest) }

  private fun release(
    tag: String = "v0.0.3",
    draft: Boolean = false,
    prerelease: Boolean = false,
    assets: JSONArray = JSONArray().put(asset())
  ) = JSONObject()
    .put("tag_name", tag)
    .put("draft", draft)
    .put("prerelease", prerelease)
    .put("assets", assets)
    .toString()

  private fun installed(
    versionName: String = "0.0.2",
    versionCode: Long = 2,
    certs: Set<String> = setOf(cert)
  ) = InstalledApp(UPDATE_PACKAGE, versionName, versionCode, certs)

  private fun archive(
    packageName: String = UPDATE_PACKAGE,
    versionName: String = "0.0.3",
    versionCode: Long = 3,
    certs: Set<String> = setOf(cert)
  ) = ArchiveApp(packageName, versionName, versionCode, certs)

  @Test
  fun parsesStableReleaseAndOfficialApk() {
    val parsed = parseLatestRelease(release())
    assertEquals("v0.0.3", parsed.tag)
    assertEquals("0.0.3", parsed.versionName)
    assertEquals(12L, parsed.apkSize)
    assertEquals(sampleDigest, parsed.sha256)
  }

  @Test
  fun rejectsPrereleaseDraftMissingDigestAndDebugApk() {
    assertThrows(AppUpdateException::class.java) { parseLatestRelease(release(prerelease = true)) }
    assertThrows(AppUpdateException::class.java) { parseLatestRelease(release(draft = true)) }
    assertThrows(AppUpdateException::class.java) { parseLatestRelease(release(tag = "v0.0.3-rc1")) }
    assertThrows(AppUpdateException::class.java) { parseLatestRelease(release(tag = "0.0.3")) }
    assertThrows(AppUpdateException::class.java) {
      parseLatestRelease(release(assets = JSONArray().put(asset(digest = null))))
    }
    val missing = assertThrows(AppUpdateException::class.java) {
      parseLatestRelease(release(assets = JSONArray().put(asset(name = "savehub-android-debug.apk"))))
    }
    assertTrue(missing.message!!.contains(UPDATE_APK_NAME))
  }

  @Test
  fun rejectsUntrustedDownloadUrls() {
    assertThrows(AppUpdateException::class.java) {
      parseLatestRelease(
        release(assets = JSONArray().put(asset(url = "http://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/$UPDATE_APK_NAME")))
      )
    }
    assertThrows(AppUpdateException::class.java) {
      parseLatestRelease(
        release(assets = JSONArray().put(asset(url = "https://evil.example/savehub-android.apk")))
      )
    }
    assertThrows(AppUpdateException::class.java) {
      requireApkDownloadUrl(
        "https://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/savehub-android-debug.apk",
        "v0.0.3",
        initial = true
      )
    }
    requireApkDownloadUrl("https://objects.githubusercontent.com/github-production-release-asset/1", "v0.0.3", initial = false)
    requireLatestApiUrl()
    val current = requireApkDownloadUrl(
      "https://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/$UPDATE_APK_NAME",
      "v0.0.3",
      initial = true
    )
    assertEquals(
      "objects.githubusercontent.com",
      resolveUpdateRedirect(current, "https://objects.githubusercontent.com/github-production-release-asset/1", 0, "v0.0.3", api = false).host
    )
    assertThrows(AppUpdateException::class.java) {
      resolveUpdateRedirect(current, "https://evil.example/savehub-android.apk", 0, "v0.0.3", api = false)
    }
    assertThrows(AppUpdateException::class.java) {
      resolveUpdateRedirect(current, "http://objects.githubusercontent.com/asset", 0, "v0.0.3", api = false)
    }
  }

  @Test
  fun comparesStableVersionsAndSkipsDowngrades() {
    assertTrue(compareStableVersions("0.0.3", "0.0.2") > 0)
    assertEquals(0, compareStableVersions("v0.0.2", "0.0.2"))
    val latest = parseLatestRelease(release())
    assertEquals(latest, newerRelease("0.0.2", latest))
    assertNull(newerRelease("0.0.3", latest))
    assertNull(newerRelease("0.0.4", latest))
  }

  @Test
  fun verifiesDownloadedSizeAndSha256() {
    val file = File.createTempFile("savehub-update", ".apk")
    try {
      file.writeBytes(ByteArray(12) { 1 })
      val hash = sha256Hex(file)
      val release = AppRelease("v0.0.3", "0.0.3", 12, hash, "https://github.com/CrystalVibe28/GameSave-SyncTool/releases/download/v0.0.3/$UPDATE_APK_NAME")
      verifyDownloadedApk(file, release)
      file.writeBytes(ByteArray(12) { 2 })
      assertThrows(AppUpdateException::class.java) { verifyDownloadedApk(file, release) }
      file.writeBytes(ByteArray(11) { 1 })
      assertThrows(AppUpdateException::class.java) { verifyDownloadedApk(file, release) }
    } finally {
      file.delete()
    }
  }

  @Test
  fun requiresSamePackageOfficialSignatureAndHigherVersionCode() {
    val release = parseLatestRelease(release())
    verifyApkIdentity(installed(), archive(), release)
    assertThrows(AppUpdateException::class.java) {
      verifyApkIdentity(installed(), archive(packageName = "other.app"), release)
    }
    assertThrows(AppUpdateException::class.java) {
      verifyApkIdentity(installed(), archive(versionName = "0.0.4"), release)
    }
    assertThrows(AppUpdateException::class.java) {
      verifyApkIdentity(installed(versionCode = 3), archive(versionCode = 3), release)
    }
    assertThrows(AppUpdateException::class.java) {
      verifyApkIdentity(installed(), archive(certs = setOf("b".repeat(64))), release)
    }
  }

  @Test
  fun debugInstallCannotOverwriteAndMustWarnAboutDataLoss() {
    val error = assertThrows(AppUpdateException::class.java) {
      verifyApkIdentity(installed(certs = setOf("c".repeat(64))), archive(), parseLatestRelease(release()))
    }
    val message = error.message!!
    assertTrue(message.contains("簽章"))
    assertTrue(message.contains("解除安裝"))
    assertTrue(message.contains("同步"))
    assertTrue(message.contains("匯出"))
  }

  @Test
  fun asksForInstallPermissionOnlyAfterApkIsReady() {
    assertFalse(needsInstallPermissionPrompt(downloaded = false, canInstallPackages = false))
    assertFalse(needsInstallPermissionPrompt(downloaded = true, canInstallPackages = true))
    assertTrue(needsInstallPermissionPrompt(downloaded = true, canInstallPackages = false))
  }
}
