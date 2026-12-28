# The separately installed AndroidTest APK shares the target's Kotlin runtime.
-keep class kotlin.** { *; }
-keep class androidx.lifecycle.** { *; }
-keep class androidx.arch.** { *; }
