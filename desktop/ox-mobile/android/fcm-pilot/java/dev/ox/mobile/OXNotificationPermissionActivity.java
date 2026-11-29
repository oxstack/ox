package dev.ox.mobile;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Bundle;

/**
 * A transparent Activity that owns one Android 13+ permission prompt.
 *
 * <p>GpuiInputActivity cannot be changed from this pilot without editing the
 * shared GPUI host, so this small Activity supplies the missing
 * {@code onRequestPermissionsResult} callback and finishes immediately.</p>
 *
 * <p>The ticket comes from the Intent. It completes only the request that
 * started this Activity, so a stale or recreated instance cannot answer a
 * retry or a later prompt.</p>
 */
public final class OXNotificationPermissionActivity extends Activity {
    private static final int REQUEST_NOTIFICATIONS = 9411;

    private long ticket = -1;
    private boolean answered;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        ticket = getIntent().getLongExtra(OXNotificationPermission.EXTRA_TICKET, -1L);
        if (!OXNotificationPermission.claim(ticket)) {
            finish();
            return;
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            finishWith(OXNotificationPermission.NOT_REQUIRED);
            return;
        }
        if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                == PackageManager.PERMISSION_GRANTED) {
            finishWith(OXNotificationPermission.GRANTED);
            return;
        }
        try {
            requestPermissions(new String[] { Manifest.permission.POST_NOTIFICATIONS },
                    REQUEST_NOTIFICATIONS);
        } catch (RuntimeException error) {
            finishWith(OXNotificationPermission.UNKNOWN);
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(code, permissions, results);
        if (code != REQUEST_NOTIFICATIONS) return;
        int granted = results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED
                ? OXNotificationPermission.GRANTED
                : OXNotificationPermission.DENIED;
        finishWith(granted);
    }

    @Override
    protected void onDestroy() {
        if (!answered) finishWith(OXNotificationPermission.UNKNOWN);
        super.onDestroy();
    }

    private void finishWith(int result) {
        if (answered) return;
        answered = true;
        OXNotificationPermission.complete(ticket, result);
        finish();
    }
}
