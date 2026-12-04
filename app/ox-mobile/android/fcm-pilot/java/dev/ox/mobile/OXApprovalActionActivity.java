package dev.ox.mobile;

import android.app.Activity;
import android.app.KeyguardManager;
import android.content.Intent;
import android.os.Build;
import android.os.Bundle;

/** Private receiver for authenticated notification buttons. */
public final class OXApprovalActionActivity extends Activity {
    static final String EXTRA_DECISION = "decision";
    static final int ALLOW_ONCE = 1;
    static final int DENY = 2;
    private static final String LAUNCHER = "dev.gpui.mobile.GpuiInputActivity";
    private boolean handled;

    @Override
    protected void onCreate(Bundle restored) {
        super.onCreate(restored);
        if (restored != null || getIntent() == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
            finish();
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        // A notification action may start the Activity while Android is
        // still dismissing the keyguard. Wait until its window takes focus.
        if (!hasFocus || handled || isFinishing()) return;
        handled = true;
        openDecision(getIntent());
        finish();
    }

    private void openDecision(Intent request) {
        int decision = request.getIntExtra(EXTRA_DECISION, 0);
        String reference = request.getStringExtra(OXApprovalIntents.EXTRA_APPROVAL_REF);
        String hint = request.getStringExtra(OXApprovalIntents.EXTRA_PAIRING_HINT);
        if ((decision != ALLOW_ONCE && decision != DENY)
                || !OXApprovalIntents.canonical(reference) || !OXApprovalIntents.canonical(hint)) {
            return;
        }
        Intent launcher = new Intent(Intent.ACTION_MAIN)
                .setClassName(this, LAUNCHER)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        KeyguardManager keyguard = getSystemService(KeyguardManager.class);
        boolean captured = false;
        if (keyguard != null && keyguard.isDeviceSecure() && !keyguard.isDeviceLocked()) {
            try {
                System.loadLibrary("ox_mobile");
                captured = nativeCaptureDecision(reference, hint, decision);
            } catch (UnsatisfiedLinkError ignored) {
                // A missing bridge leaves the request available for review.
            }
        }
        if (!captured) {
            launcher.setAction(OXApprovalIntents.ACTION_APPROVAL)
                    .putExtra(OXApprovalIntents.EXTRA_APPROVAL_REF, reference)
                    .putExtra(OXApprovalIntents.EXTRA_PAIRING_HINT, hint);
        }
        OXApprovalNotification.cancel(this, reference, hint);
        startActivity(launcher);
    }

    private static native boolean nativeCaptureDecision(String reference, String hint, int decision);
}
