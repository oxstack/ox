package dev.ox.mobile;

import android.app.Activity;
import android.content.res.Configuration;
import android.os.Build;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

/**
 * Hands Android's system Back to the GPUI application while it has somewhere
 * to go back to. Nothing is registered at the root, so Android shows its own
 * back-to-home preview there and leaves the app as it always has.
 *
 * Before Android 13 the patched GpuiInputActivity asks from onBackPressed.
 */
public final class OxBack {
    private OxBack() {}

    public static void setEnabled(Activity activity, boolean enabled) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return;
        activity.runOnUiThread(() -> Registration.update(activity, enabled));
    }

    /** Whether an Escape key event can only have come from Back. */
    public static boolean escapeIsBack(Activity activity) {
        return Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU
                && activity.getResources().getConfiguration().keyboard
                        == Configuration.KEYBOARD_NOKEYS;
    }

    /** Loaded only where the android.window classes exist. Runs on the UI thread. */
    private static final class Registration {
        private static Activity owner;
        private static final OnBackInvokedCallback CALLBACK = OxBack::nativeBack;

        static void update(Activity activity, boolean enabled) {
            Activity next = enabled && !activity.isDestroyed() ? activity : null;
            if (owner == next) return;
            if (owner != null) {
                owner.getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(CALLBACK);
            }
            owner = next;
            if (next != null) {
                next.getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                        OnBackInvokedDispatcher.PRIORITY_DEFAULT, CALLBACK);
            }
        }
    }

    private static native void nativeBack();
}
