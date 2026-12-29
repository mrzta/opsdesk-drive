package com.opsdesk.drive

import ai.onnxruntime.OnnxTensor
import ai.onnxruntime.OrtEnvironment
import ai.onnxruntime.OrtSession
import android.graphics.Bitmap
import com.opsdesk.drive.ffi.PhotoWords
import com.opsdesk.drive.ffi.photoNumbers
import java.io.File
import java.nio.ByteBuffer
import java.nio.FloatBuffer
import java.nio.LongBuffer

/**
 * Runs the recognition model on this phone. Its two halves turn a picture and words into lists of numbers
 * that are close to each other when the words describe the picture. The files are the same as on a PC, and
 * so are the answers.
 */
class PhotoModel(private val folder: File) : AutoCloseable {
    // It must not tell anyone how it is used. The manifest also takes away the part that could.
    private val engine = OrtEnvironment.getEnvironment().apply { setTelemetry(false) }
    private var pictures: OrtSession? = null
    private var words: OrtSession? = null
    private var pieces: PhotoWords? = null

    @Synchronized
    fun look(picture: Bitmap): List<Float> {
        val session = pictures ?: open("pictures.onnx").also { pictures = it }
        val numbers = photoNumbers(pixels(picture), picture.width.toUInt(), picture.height.toUInt()).toFloatArray()
        return OnnxTensor.createTensor(engine, FloatBuffer.wrap(numbers), longArrayOf(1, 3, SIDE, SIDE))
            .use { run(session, it) }
    }

    @Synchronized
    fun understand(text: String): List<Float> {
        val session = words ?: open("words.onnx").also { words = it }
        val split = pieces ?: PhotoWords.open(File(folder, "pieces.bin").path).also { pieces = it }
        val numbers = split.numbers(text).toLongArray()
        return OnnxTensor.createTensor(engine, LongBuffer.wrap(numbers), longArrayOf(1, numbers.size.toLong()))
            .use { run(session, it) }
    }

    private fun open(name: String): OrtSession = OrtSession.SessionOptions().use {
        it.setIntraOpNumThreads(Runtime.getRuntime().availableProcessors().div(2).coerceIn(1, 4))
        // Waiting threads would otherwise keep the processor busy between two photos.
        it.addConfigEntry("session.intra_op.allow_spinning", "0")
        engine.createSession(File(folder, name).path, it)
    }

    private fun run(session: OrtSession, input: OnnxTensor): List<Float> =
        session.run(mapOf(session.inputNames.first() to input)).use {
            val list = (it[0] as OnnxTensor).floatBuffer
            List(list.remaining()) { at -> list[at] }
        }

    /** Red, green, blue and opacity, one byte each, whatever kind of picture it is. */
    private fun pixels(picture: Bitmap): ByteArray {
        val plain = if (picture.config == Bitmap.Config.ARGB_8888) picture
        else picture.copy(Bitmap.Config.ARGB_8888, false)
        return ByteArray(plain.width * plain.height * 4).also { plain.copyPixelsToBuffer(ByteBuffer.wrap(it)) }
    }

    @Synchronized
    override fun close() {
        pictures?.close()
        words?.close()
        pieces?.close()
        pictures = null
        words = null
        pieces = null
    }

    private companion object {
        const val SIDE = 224L
    }
}
