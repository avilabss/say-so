package sayso

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.Context
import android.os.Build
import android.os.Build.VERSION.SDK_INT
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.CookieHandler
import java.net.HttpURLConnection
import java.net.URL

/**
 * Call it in Application.onCreate. The version is that of the installed package. The folder is one of the app's own, for this
 * alone. Give test builds another one if they have the same application ID, or a yes given in them counts for the real one too.
 */
@JvmOverloads
fun startSaySo(context: Context, server: String, name: String, folder: File = context.filesDir.resolve("say-so")): SaySo {
    val installed = context.packageManager.getPackageInfo(context.packageName, 0)
    val build = if (SDK_INT >= Build.VERSION_CODES.P) installed.longVersionCode else @Suppress("DEPRECATION") installed.versionCode.toLong()
    val app = App(server, name, installed.versionName ?: "", build.toString())
    val saySo = SaySo.start(app, folder.path, AndroidPlatform(context))
    if (SDK_INT >= Build.VERSION_CODES.R) {
        // Android keeps it with its record of how the app ended, where it would otherwise not say which version that was
        try {
            context.getSystemService(ActivityManager::class.java).setProcessStateSummary(saySo.origin())
        } catch (_: RuntimeException) {
            // Android refuses it when an app starts too often in a short time. A crash of this run then goes unreported
        }
    }
    noteExceptions(saySo)
    return saySo
}

/** Android's own record of an exception says neither where it was nor what caused it. */
private fun noteExceptions(saySo: SaySo) {
    val others = Thread.getDefaultUncaughtExceptionHandler()
    Thread.setDefaultUncaughtExceptionHandler { thread, error ->
        try {
            // Four causes and 128 places are what a report holds. An error can be its own cause
            saySo.threw("kotlin", generateSequence(error) { it.cause }.take(4).map { cause ->
                Thrown(cause.javaClass.name, cause.stackTrace.take(128).map { place ->
                    Function("${place.className}.${place.methodName}", place.lineNumber.takeIf { it > 0 }?.toUInt())
                })
            }.toList())
        } finally {
            others?.uncaughtException(thread, error)
        }
    }
}

/** Milliseconds, for connecting and for an answer. Long enough for a bad mobile connection, and nobody waits for it. */
private const val TIMEOUT = 15_000

/** Called from Rust, where an exception that comes out of here would end the app. */
private class AndroidPlatform(private val context: Context) : Platform {
    override fun device() = Device(
        system = "android",
        version = Build.VERSION.RELEASE,
        mainVersion = Build.VERSION.RELEASE.substringBefore('.').toUByteOrNull(),
        model = Build.MODEL,
        // Before Android 12 its record of a native crash doesn't say where it was
        notesNativeCrashes = SDK_INT >= Build.VERSION_CODES.S,
    )

    override fun post(url: String, body: ByteArray): Posted {
        var isConnected = false
        var connection: HttpURLConnection? = null
        return try {
            // Opening it takes over the app's cookies, if it keeps any this way, and there is no way to leave them out. The lock is
            // the one that setDefault takes
            connection = synchronized(CookieHandler::class.java) {
                if (CookieHandler.getDefault() != null) return Posted.NotSent
                URL(url).openConnection() as HttpURLConnection
            }

            connection.requestMethod = "POST"
            connection.connectTimeout = TIMEOUT
            connection.readTimeout = TIMEOUT
            connection.instanceFollowRedirects = false
            connection.doOutput = true
            // Otherwise Android may send it a second time without telling
            connection.setFixedLengthStreamingMode(body.size)
            connection.setRequestProperty("Content-Type", "application/json")
            // Its own one names the phone's model and build
            connection.setRequestProperty("User-Agent", "say-so")
            connection.setRequestProperty("Connection", "close")
            connection.connect()
            isConnected = true
            connection.outputStream.use { it.write(body) }
            val status = connection.responseCode
            val answer = if (status < 400) connection.inputStream else connection.errorStream
            Posted.Answered(status.toUShort(), answer?.use { it.start() } ?: ByteArray(0))
        } catch (_: IOException) {
            if (isConnected) Posted.NoAnswer else Posted.NotSent
        } catch (_: RuntimeException) {
            // Such as a SecurityException, where people can take away an app's network permission
            if (isConnected) Posted.NoAnswer else Posted.NotSent
        } finally {
            connection?.disconnect()
        }
    }

    /** At most 1 KB. The server's longest answer has 25 bytes. */
    private fun InputStream.start(): ByteArray {
        val bytes = ByteArray(1024)
        var size = 0
        while (size < bytes.size) {
            val more = read(bytes, size, bytes.size - size)
            if (more < 0) break
            size += more
        }
        return bytes.copyOf(size)
    }

    override fun crashes(after: Long): List<SystemCrash> {
        if (SDK_INT < Build.VERSION_CODES.R) return emptyList()
        val exits = try {
            context.getSystemService(ActivityManager::class.java).getHistoricalProcessExitReasons(null, 0, 0)
        } catch (_: RuntimeException) {
            return emptyList() // Android itself is ending
        }
        return exits.mapNotNull { exit ->
            val hang = exit.reason == ApplicationExitInfo.REASON_ANR
            if (exit.timestamp <= after || !hang && exit.reason != ApplicationExitInfo.REASON_CRASH_NATIVE) return@mapNotNull null
            val record = try {
                exit.traceInputStream?.use { it.readBytes() }
            } catch (_: IOException) {
                null // Android has thrown it away in the meantime
            }
            record?.let { SystemCrash(exit.timestamp, exit.processStateSummary ?: ByteArray(0), hang, it) }
        }
    }
}
