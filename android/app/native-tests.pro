# The AndroidX test runner discovers test classes and JUnit metadata at runtime.
-keep class ** { *; }
-keepattributes *Annotation*,InnerClasses,EnclosingMethod,Signature
-dontwarn com.google.errorprone.annotations.CanIgnoreReturnValue
-dontwarn com.google.errorprone.annotations.MustBeClosed
