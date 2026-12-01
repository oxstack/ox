package dev.ox.mobile;

import android.app.Activity;
import android.os.Build;
import android.view.HapticFeedbackConstants;
import android.view.View;
import android.view.Window;

/**
 * Triggers native Android tactile feedback on the UI thread while honoring the
 * user's system haptic settings.
 */
public final class OxHaptics {
    private OxHaptics() {}

    public static void trigger(Activity activity, int kind) {
        if (activity == null) return;
        final int constant = constantFor(kind);
        activity.runOnUiThread(() -> {
            if (activity.isFinishing() || activity.isDestroyed()) return;
            Window window = activity.getWindow();
            if (window == null) return;
            View decor = window.getDecorView();
            if (decor != null) {
                decor.performHapticFeedback(constant);
            }
        });
    }

    private static int constantFor(int kind) {
        switch (kind) {
            case 0: // Light
                return HapticFeedbackConstants.KEYBOARD_TAP;
            case 1: // Medium
                return HapticFeedbackConstants.VIRTUAL_KEY;
            case 2: // Success
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    return HapticFeedbackConstants.CONFIRM;
                }
                return HapticFeedbackConstants.VIRTUAL_KEY;
            case 3: // Warning
                return HapticFeedbackConstants.LONG_PRESS;
            case 4: // Error
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    return HapticFeedbackConstants.REJECT;
                }
                return HapticFeedbackConstants.LONG_PRESS;
            default:
                return HapticFeedbackConstants.KEYBOARD_TAP;
        }
    }
}
