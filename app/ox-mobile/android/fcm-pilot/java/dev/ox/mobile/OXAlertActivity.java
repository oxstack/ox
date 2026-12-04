package dev.ox.mobile;

import android.content.Intent;
import dev.gpui.mobile.GpuiInputActivity;

/** Reuses the running GPUI activity when the Firebase click intent arrives. */
public final class OXAlertActivity extends GpuiInputActivity {
    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        if (intent != null && OXApprovalIntents.ACTION_APPROVAL.equals(intent.getAction())) {
            setIntent(intent);
            nativeCaptureAlert();
        }
    }

    private static native void nativeCaptureAlert();
}
