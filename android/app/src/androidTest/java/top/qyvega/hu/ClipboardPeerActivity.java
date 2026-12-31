package top.qyvega.hu;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Bundle;

// Runs under the instrumentation APK's own UID, without the target APK's
// class loader. Only the signed debug app on a disposable emulator can use it.
public final class ClipboardPeerActivity extends Activity {
    private boolean scheduled;

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        String caller = getCallingPackage();
        if (!("ranchu".equals(Build.HARDWARE) || "goldfish".equals(Build.HARDWARE) ||
                Build.PRODUCT.startsWith("sdk_gphone")) ||
                (!"top.qyvega.hu.debug".equals(caller) && !"top.qyvega.hu.nativeqa.debug".equals(caller)) ||
                !getPackageName().equals(caller + ".test") ||
                getPackageManager().checkSignatures(caller, getPackageName()) != PackageManager.SIGNATURE_MATCH) {
            finish();
        }
    }

    @Override public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (scheduled || !focused || isFinishing()) return;
        scheduled = true;
        getWindow().getDecorView().postDelayed(() -> {
            if (hasWindowFocus() && !isFinishing() && getIntent().getBooleanExtra("copy", false)) {
                getSystemService(ClipboardManager.class).setPrimaryClip(
                        ClipData.newPlainText("fixture", "Hu→Mac"));
            }
            finish();
        }, 500);
    }
}
