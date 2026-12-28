# Keep JNI callback names, original stack traces and SSH algorithms that are
# loaded by class name. R8 discards unreferenced AndroidX helpers, including
# LinkifyCompat's deprecated android.webkit.WebView.findAddress branch.
-dontobfuscate
-keep class top.qyvega.hu.** { *; }
-keep class com.jcraft.jsch.** { *; }
-keep class org.bouncycastle.** { *; }

# Optional JSch connectors (Pageant and external Unix agents), Kerberos,
# alternate logging backends and the BC desktop LDAP provider. The Android
# tunnel uses JSch over TCP, a pinned host key and profile credentials.
-dontwarn com.sun.jna.Memory
-dontwarn com.sun.jna.Pointer
-dontwarn com.sun.jna.platform.win32.**
-dontwarn org.ietf.jgss.**
-dontwarn org.newsclub.net.unix.**
-dontwarn org.apache.logging.log4j.**
-dontwarn org.slf4j.**
-dontwarn javax.naming.**
