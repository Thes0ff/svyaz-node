package app.svyaz.node

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.webkit.MimeTypeMap
import androidx.annotation.Keep
import androidx.core.content.FileProvider
import java.io.File

// Called by name from Rust. Keep the FileProvider call visible to R8.
@Keep
object DownloadedFiles {
    @JvmStatic
    fun dispatch(host: Context, path: String, mime: String, share: Boolean): String? {
        val file = File(path)
        val type = mime.substringBefore(';').trim().lowercase()
            .takeUnless { it.isEmpty() || it == "application/octet-stream" }
            ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase())
            ?: "application/octet-stream"
        return try {
            val uri = FileProvider.getUriForFile(host, "${host.packageName}.fileprovider", file)
            val intent = if (share) {
                Intent(Intent.ACTION_SEND).setType(type).putExtra(Intent.EXTRA_STREAM, uri).apply {
                    clipData = ClipData.newRawUri(null, uri)
                }
            } else {
                Intent(Intent.ACTION_VIEW).setDataAndType(uri, type)
            }
            intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            val launch = if (share) Intent.createChooser(intent, null) else intent
            host.startActivity(launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            null
        } catch (_: ActivityNotFoundException) {
            host.uiString(R.string.file_no_handler)
        } catch (_: IllegalArgumentException) {
            host.uiString(R.string.file_access_error)
        } catch (_: SecurityException) {
            host.uiString(R.string.file_access_error)
        }
    }
}
