# JNA finds these by name.
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-keep class com.opsdesk.drive.ffi.** { *; }
-dontwarn java.awt.**
# The native part of the recognition engine finds these by name. What it would report its use with is left
# out, see the manifest.
-keep class !ai.onnxruntime.telemetry.**,!ai.onnxruntime.TelemetryInitializer,ai.onnxruntime.** { *; }
