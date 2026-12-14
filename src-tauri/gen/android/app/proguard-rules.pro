# GlobeTune JNI bridge keeps: Rust resolves these members by name at
# runtime (native callbacks invoked from Kotlin, service entry points
# referenced from AndroidManifest), so R8 must not rename/remove them.
-keepclassmembers class com.globetune.radio.MainActivity {
    native <methods>;
}
-keep class com.globetune.radio.GlobeTuneService {
    public void updateMetadata(java.lang.String, java.lang.String);
}
-keepclassmembers class com.globetune.radio.GlobeTuneService$Companion {
    public static com.globetune.radio.GlobeTuneService instance;
}
