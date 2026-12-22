package com.ldjx.accountmanager

import android.Manifest
import android.content.ContentValues
import android.content.Context
import android.content.pm.PackageManager
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import java.io.File
import java.io.OutputStream

class AccountDownloadFileProvider : FileProvider()

internal object AndroidDownloads {
    data class Saved(
        val filename: String,
        val mimeType: String,
        val openUri: Uri?,
        val publicDownloads: Boolean,
        val directory: File? = null,
        val inGallery: Boolean = false,
        val gallerySubdir: String? = null,
    )

    private enum class GalleryKind {
        NONE,
        IMAGE,
        VIDEO,
    }

    private fun normalizeMimeType(filename: String, mimeType: String): String {
        val clean = mimeType.substringBefore(';').trim().lowercase()
        if (clean == "image/jpg") return "image/jpeg"
        if (clean.isNotEmpty() && clean != "application/octet-stream") return clean
        return when (filename.substringAfterLast('.', "").lowercase()) {
            "png" -> "image/png"
            "jpg", "jpeg" -> "image/jpeg"
            "webp" -> "image/webp"
            "gif" -> "image/gif"
            "heic" -> "image/heic"
            "heif" -> "image/heif"
            "bmp" -> "image/bmp"
            "mp4", "m4v" -> "video/mp4"
            "mov" -> "video/quicktime"
            "webm" -> "video/webm"
            "mkv" -> "video/x-matroska"
            "3gp" -> "video/3gpp"
            "avi" -> "video/x-msvideo"
            else -> clean.ifEmpty { "application/octet-stream" }
        }
    }

    private fun galleryKindForMime(mimeType: String): GalleryKind {
        val clean = mimeType.substringBefore(';').trim().lowercase()
        if (clean.startsWith("image/") &&
            clean != "image/svg+xml" &&
            clean != "image/x-icon" &&
            clean != "image/vnd.microsoft.icon"
        ) {
            return GalleryKind.IMAGE
        }
        if (clean.startsWith("video/")) {
            return GalleryKind.VIDEO
        }
        return GalleryKind.NONE
    }

    fun save(context: Context, filename: String, mimeType: String, writer: (OutputStream) -> Unit): Saved {
        require(filename.isNotBlank() && filename != "." && filename != ".." &&
            filename.none { it == '/' || it == '\\' || it.isISOControl() }) {
            AccountSessionLanguage.text("无效的文件名", "Invalid filename")
        }
        val effectiveMime = normalizeMimeType(filename, mimeType)
        val galleryKind = galleryKindForMime(effectiveMime)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val resolver = context.contentResolver
            var usedGalleryKind = GalleryKind.NONE
            val uri = when (galleryKind) {
                GalleryKind.IMAGE -> {
                    val imgValues = ContentValues().apply {
                        put(MediaStore.Images.Media.DISPLAY_NAME, filename)
                        put(MediaStore.Images.Media.MIME_TYPE, effectiveMime)
                        put(MediaStore.Images.Media.RELATIVE_PATH, "${Environment.DIRECTORY_PICTURES}/Diehao/")
                        put(MediaStore.Images.Media.IS_PENDING, 1)
                    }
                    runCatching {
                        resolver.insert(MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY), imgValues)
                    }.getOrNull()?.also { usedGalleryKind = GalleryKind.IMAGE }
                }
                GalleryKind.VIDEO -> {
                    val videoValues = ContentValues().apply {
                        put(MediaStore.Video.Media.DISPLAY_NAME, filename)
                        put(MediaStore.Video.Media.MIME_TYPE, effectiveMime)
                        put(MediaStore.Video.Media.RELATIVE_PATH, "${Environment.DIRECTORY_MOVIES}/Diehao/")
                        put(MediaStore.Video.Media.IS_PENDING, 1)
                    }
                    runCatching {
                        resolver.insert(MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY), videoValues)
                    }.getOrNull()?.also { usedGalleryKind = GalleryKind.VIDEO }
                }
                GalleryKind.NONE -> null
            } ?: run {
                val values = ContentValues().apply {
                    put(MediaStore.Downloads.DISPLAY_NAME, filename)
                    put(MediaStore.Downloads.MIME_TYPE, effectiveMime)
                    put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/")
                    put(MediaStore.Downloads.IS_PENDING, 1)
                }
                val collection = MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
                resolver.insert(collection, values)
                    ?: error(AccountSessionLanguage.text("无法创建下载文件", "Unable to create download file"))
            }
            try {
                resolver.openOutputStream(uri, "w")?.use(writer)
                    ?: error(AccountSessionLanguage.text("无法写入下载文件", "Unable to write download file"))
                val pendingColumn = when (usedGalleryKind) {
                    GalleryKind.IMAGE -> MediaStore.Images.Media.IS_PENDING
                    GalleryKind.VIDEO -> MediaStore.Video.Media.IS_PENDING
                    GalleryKind.NONE -> MediaStore.Downloads.IS_PENDING
                }
                val published = resolver.update(uri, ContentValues().apply {
                    put(pendingColumn, 0)
                }, null, null)
                check(published > 0) {
                    AccountSessionLanguage.text("无法发布下载文件", "Unable to publish download file")
                }
                val actualName = runCatching {
                    resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
                        if (cursor.moveToFirst()) cursor.getString(0) else null
                    }
                }.getOrNull()?.takeIf { it.isNotBlank() } ?: filename
                val subdir = when (usedGalleryKind) {
                    GalleryKind.IMAGE -> "Pictures/Diehao"
                    GalleryKind.VIDEO -> "Movies/Diehao"
                    GalleryKind.NONE -> null
                }
                return Saved(
                    actualName,
                    effectiveMime,
                    uri,
                    publicDownloads = true,
                    inGallery = usedGalleryKind != GalleryKind.NONE,
                    gallerySubdir = subdir,
                )
            } catch (error: Throwable) {
                runCatching { resolver.delete(uri, null, null) }
                throw error
            }
        }

        val publicDownloads = ContextCompat.checkSelfPermission(context, Manifest.permission.WRITE_EXTERNAL_STORAGE) ==
            PackageManager.PERMISSION_GRANTED && Environment.getExternalStorageState() == Environment.MEDIA_MOUNTED
        val usedGalleryKind = if (publicDownloads) galleryKind else GalleryKind.NONE
        val directory = when {
            usedGalleryKind == GalleryKind.IMAGE -> File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_PICTURES), "Diehao")
            usedGalleryKind == GalleryKind.VIDEO -> File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_MOVIES), "Diehao")
            publicDownloads -> Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
            else -> context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: File(context.filesDir, "Download")
        }
        check(directory.isDirectory || directory.mkdirs() || directory.isDirectory) {
            AccountSessionLanguage.text("无法创建下载目录", "Unable to create download folder")
        }
        val dot = filename.lastIndexOf('.')
        val stem = if (dot > 0) filename.substring(0, dot) else filename
        val suffix = if (dot > 0) filename.substring(dot) else ""
        var counter = 0
        var file: File
        do {
            file = File(directory, if (counter == 0) filename else "$stem ($counter)$suffix")
            counter += 1
        } while (!file.createNewFile())
        try {
            file.outputStream().use(writer)
        } catch (error: Throwable) {
            file.delete()
            throw error
        }
        if (publicDownloads) {
            MediaScannerConnection.scanFile(context, arrayOf(file.absolutePath), arrayOf(effectiveMime), null)
        }
        val uri = runCatching {
            FileProvider.getUriForFile(context, "${context.packageName}.downloadprovider", file)
        }.getOrNull()
        val subdir = when (usedGalleryKind) {
            GalleryKind.IMAGE -> "Pictures/Diehao"
            GalleryKind.VIDEO -> "Movies/Diehao"
            GalleryKind.NONE -> null
        }
        return Saved(
            file.name,
            effectiveMime,
            uri,
            publicDownloads,
            directory,
            inGallery = usedGalleryKind != GalleryKind.NONE,
            gallerySubdir = subdir,
        )
    }
}
