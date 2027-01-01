package com.opsdesk.drive

import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeReader
import com.google.zxing.qrcode.QRCodeWriter
import com.opsdesk.drive.ui.readQrCode
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ScannerTest {
    private val text = "OpsDesk Drive sign-in, scan it in the app: drive.example.com:9443 " +
        "offer.0123456789abcdef0123456789abcdef.AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"

    /** As a camera gives it: rows that are longer than the picture, and the last one that is not. */
    private fun picture(rowLength: Int = 704, turned: Boolean = false): ByteArray {
        val code = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, 300, 300)
        val bytes = ByteArray(rowLength * (HEIGHT - 1) + WIDTH) { 90 }
        for (y in 0 until 300) for (x in 0 until 300) {
            val dark = if (turned) code[y, 299 - x] else code[x, y]
            bytes[(y + 80) * rowLength + x + 170] = if (dark) 30 else 200.toByte()
        }
        return bytes
    }

    private fun read(bytes: ByteArray, rowLength: Int = 704) = readQrCode(QRCodeReader(), bytes, rowLength, WIDTH, HEIGHT)

    @Test
    fun aCodeIsReadUprightAndTurned() {
        assertEquals(text, read(picture()))
        assertEquals(text, read(picture(turned = true)))
        assertEquals(text, read(picture(rowLength = WIDTH), WIDTH))
    }

    @Test
    fun aPictureWithoutOneIsNothing() {
        assertNull(read(ByteArray(704 * HEIGHT)))
        assertNull(read(ByteArray(704 * HEIGHT) { (it * 31).toByte() }))
    }

    private companion object {
        const val WIDTH = 640
        const val HEIGHT = 480
    }
}
